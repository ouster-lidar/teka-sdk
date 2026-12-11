#![forbid(unsafe_code)]

use anyhow::{anyhow, bail, ensure, Context, Result};
#[cfg(target_os = "linux")]
use secret_service::{
    blocking::{Collection, Item, SecretService},
    EncryptionType,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
#[cfg(target_os = "linux")]
use std::{collections::HashMap, io::IsTerminal};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File, OpenOptions},
    io::Write,
    path::PathBuf,
};

use crate::device::{canonical_url, dns_hostname};

#[cfg(target_os = "macos")]
use security_framework::{
    item::{update_item, ItemClass, ItemSearchOptions, ItemUpdateOptions},
    os::macos::keychain::{SecKeychain, SecPreferencesDomain::User},
};

const SERVICE: &str = "teka-cli";
#[cfg(target_os = "macos")]
const ITEM_NOT_FOUND: i32 = -25300; // errSecItemNotFound

#[derive(Clone, Default, Deserialize, Serialize)]
pub(crate) struct Metadata {
    pub pn: Option<String>,
    pub sn: Option<String>,
}

#[derive(Deserialize, Serialize)]
pub(crate) struct KnownBox {
    pub url: String,
    #[serde(default)]
    pub selected: bool,
    #[serde(flatten)]
    pub metadata: Metadata,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    legacy_urls: BTreeSet<String>,
}

#[derive(Default)]
pub(crate) struct Config {
    pub boxes: BTreeMap<String, KnownBox>,
    conflicts: BTreeMap<String, Vec<String>>,
    raw: Map<String, Value>,
}

impl Config {
    fn parse(mut raw: Map<String, Value>) -> Result<Self> {
        let mut boxes = BTreeMap::new();
        if let Some(records) = raw.get("boxes") {
            if let Some(records) = records.as_object() {
                for (hostname, record) in records {
                    match parse_box(hostname, record) {
                        Ok(record) => {
                            boxes.insert(hostname.clone(), record);
                        }
                        Err(_) => eprintln!("teka: ignoring invalid box record in configuration"),
                    }
                }
            } else {
                eprintln!("teka: ignoring invalid boxes map in configuration");
            }
        }
        let mut conflicts = BTreeMap::new();
        let mut groups = BTreeMap::<_, Vec<_>>::new();
        for (url, selected) in legacy_inventory(&raw) {
            let Some(hostname) = endpoint_hostname(&url)? else {
                eprintln!("teka: ignoring IP-only box in configuration; re-select it by hostname");
                continue;
            };
            let metadata = legacy_metadata(&raw, &url);
            groups
                .entry(hostname)
                .or_default()
                .push((url, selected, metadata));
        }
        let mut migrated = BTreeSet::new();
        for (hostname, entries) in groups {
            if let Some(record) = boxes.get(&hostname) {
                let mut conflicting = Vec::new();
                for (url, _, _) in entries {
                    if record.url == url || record.legacy_urls.contains(&url) {
                        migrated.insert(url);
                    } else {
                        conflicting.push(url);
                    }
                }
                if !conflicting.is_empty() {
                    conflicting.push(record.url.clone());
                    boxes.remove(&hostname);
                    conflicts.insert(hostname, conflicting);
                }
                continue;
            }
            if raw
                .get("boxes")
                .and_then(Value::as_object)
                .is_some_and(|records| records.contains_key(&hostname))
            {
                continue;
            }
            let serial = entries[0]
                .2
                .sn
                .as_deref()
                .map(str::trim)
                .filter(|sn| !sn.is_empty());
            if entries.len() > 1
                && (serial.is_none()
                    || entries
                        .iter()
                        .any(|(_, _, meta)| meta.sn.as_deref().map(str::trim) != serial))
            {
                let urls = entries
                    .into_iter()
                    .map(|(url, _, _)| url)
                    .collect::<Vec<_>>();
                conflicts.insert(hostname, urls);
                continue;
            }
            let (url, selected, metadata) = entries
                .iter()
                .find(|(_, selected, _)| *selected)
                .unwrap_or(&entries[0]);
            let legacy_urls = entries
                .iter()
                .map(|(url, _, _)| url.clone())
                .filter(|alias| alias != url)
                .collect::<BTreeSet<_>>();
            migrated.insert(url.clone());
            migrated.extend(legacy_urls.iter().cloned());
            boxes.insert(
                hostname,
                KnownBox {
                    url: url.clone(),
                    selected: *selected,
                    metadata: metadata.clone(),
                    legacy_urls,
                },
            );
        }
        for (hostname, urls) in &conflicts {
            eprintln!(
                "teka: hostname {hostname:?} has conflicting endpoints in configuration: {}",
                urls.join(", ")
            );
        }
        if raw.get("boxes").is_none_or(Value::is_object) {
            let records = raw
                .entry("boxes")
                .or_insert_with(|| json!({}))
                .as_object_mut()
                .unwrap();
            for (hostname, record) in &boxes {
                if !records.contains_key(hostname) {
                    records.insert(hostname.clone(), serde_json::to_value(record)?);
                }
            }
            remove_migrated(&mut raw, &migrated);
        }
        Ok(Self {
            boxes,
            conflicts,
            raw,
        })
    }

    pub(crate) fn check_hostname(&self, hostname: &str) -> Result<()> {
        if let Some(urls) = self.conflicts.get(hostname) {
            bail!("hostname {hostname:?} has conflicting endpoints in configuration: {}; resolve the saved entries first", urls.join(", "));
        }
        Ok(())
    }

    pub(crate) fn id_for_url(&self, url: &str) -> Result<Option<&str>> {
        let mut matches = self.boxes.iter().filter(|(_, record)| record.url == url);
        let id = matches.next().map(|(id, _)| id.as_str());
        ensure!(matches.next().is_none(), "multiple saved box IDs use {url}");
        Ok(id)
    }

    pub(crate) fn check_target(&self, id: &str, url: &str) -> Result<()> {
        self.check_hostname(id)?;
        if let Some(other) = self.id_for_url(url)?.filter(|other| *other != id) {
            bail!("{url} is already saved as {other}; forget that box before assigning a new ID");
        }
        Ok(())
    }

    pub(crate) fn selected(&self) -> impl Iterator<Item = (&str, &KnownBox)> {
        self.boxes
            .iter()
            .filter(|(_, record)| record.selected)
            .map(|(id, record)| (id.as_str(), record))
    }

    fn records_mut(&mut self) -> Result<&mut Map<String, Value>> {
        self.raw
            .entry("boxes")
            .or_insert_with(|| json!({}))
            .as_object_mut()
            .context("invalid boxes map in configuration")
    }
}

fn endpoint_hostname(url: &str) -> Result<Option<String>> {
    Ok(dns_hostname(&reqwest::Url::parse(url)?)?.map(str::to_owned))
}

pub(crate) fn parse_box_id(id: &str) -> Result<String> {
    let url = reqwest::Url::parse(&format!("http://{id}/"))?;
    let hostname = dns_hostname(&url)?.context("box ID must be a hostname")?;
    ensure!(
        hostname.eq_ignore_ascii_case(id),
        "box ID must be a short hostname"
    );
    Ok(hostname.to_owned())
}

fn parse_box(hostname: &str, value: &Value) -> Result<KnownBox> {
    let mut record: KnownBox = serde_json::from_value(value.clone())?;
    record.url = canonical_url(&record.url)?;
    ensure!(
        parse_box_id(hostname)? == hostname
            && endpoint_hostname(&record.url)?.is_none_or(|host| host == hostname),
        "box hostname and URL differ"
    );
    record.legacy_urls.retain(|alias| {
        canonical_url(alias).is_ok_and(|url| {
            url == *alias
                && endpoint_hostname(&url).is_ok_and(|host| host.as_deref() == Some(hostname))
        })
    });
    Ok(record)
}

fn legacy_inventory(raw: &Map<String, Value>) -> BTreeMap<String, bool> {
    let mut inventory = BTreeMap::new();
    for (field, selected) in [("devices", false), ("selected_devices", true)] {
        if let Some(values) = raw.get(field) {
            if let Some(values) = values.as_array() {
                for value in values {
                    match value
                        .as_str()
                        .and_then(|value| canonical_url(value).ok())
                        .filter(|url| endpoint_hostname(url).is_ok())
                    {
                        Some(url) => {
                            inventory.insert(url, selected);
                        }
                        None => eprintln!("teka: ignoring invalid {field} entry in configuration"),
                    }
                }
            } else {
                eprintln!("teka: ignoring invalid {field} in configuration");
            }
        }
    }
    inventory
}

fn legacy_metadata(raw: &Map<String, Value>, url: &str) -> Metadata {
    let Some(records) = raw.get("metadata").and_then(Value::as_object) else {
        return Metadata::default();
    };
    let value = records.get(url).or_else(|| {
        records.iter().find_map(|(key, value)| {
            (canonical_url(key).ok().as_deref() == Some(url)).then_some(value)
        })
    });
    value
        .and_then(|value| match serde_json::from_value(value.clone()) {
            Ok(metadata) => Some(metadata),
            Err(_) => {
                eprintln!("teka: ignoring invalid box metadata in configuration");
                None
            }
        })
        .unwrap_or_default()
}

fn remove_migrated(raw: &mut Map<String, Value>, migrated: &BTreeSet<String>) {
    let was_migrated = |value: &str| canonical_url(value).is_ok_and(|url| migrated.contains(&url));
    for field in ["devices", "selected_devices"] {
        if let Some(values) = raw.get_mut(field).and_then(Value::as_array_mut) {
            values.retain(|value| !value.as_str().is_some_and(was_migrated));
            if values.is_empty() {
                raw.remove(field);
            }
        }
    }
    if let Some(records) = raw.get_mut("metadata").and_then(Value::as_object_mut) {
        records.retain(|url, value| {
            !was_migrated(url)
                || !value.as_object().is_some_and(|fields| {
                    fields.iter().all(|(key, value)| {
                        matches!(key.as_str(), "pn" | "sn")
                            && (value.is_string() || value.is_null())
                    })
                })
        });
        if records.is_empty() {
            raw.remove("metadata");
        }
    }
}

pub(crate) fn connections() -> Result<Config> {
    let path = config_path()?;
    let contents = match fs::read(&path) {
        Ok(contents) => contents,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Config::default()),
        Err(error) => return Err(error).with_context(|| format!("read {}", path.display())),
    };
    Config::parse(
        serde_json::from_slice(&contents)
            .with_context(|| format!("invalid configuration in {}", path.display()))?,
    )
}

fn lock_config() -> Result<File> {
    let path = config_path()?.with_file_name("config.lock");
    fs::create_dir_all(path.parent().unwrap())?;
    let file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)?;
    file.lock().context("lock box configuration")?;
    Ok(file)
}

fn save_config(config: &Config) -> Result<()> {
    let path = config_path()?;
    let parent = path.parent().context("configuration path has no parent")?;
    let mut file = tempfile::NamedTempFile::new_in(parent)?;
    writeln!(file, "{}", serde_json::to_string_pretty(&config.raw)?)?;
    file.as_file().sync_all()?;
    file.persist(&path)
        .with_context(|| format!("save {}", path.display()))?;
    Ok(())
}

fn config_path() -> Result<PathBuf> {
    let directory = match std::env::var_os("XDG_CONFIG_HOME").filter(|path| !path.is_empty()) {
        Some(directory) => PathBuf::from(directory),
        None => PathBuf::from(std::env::var_os("HOME").context("HOME is not set")?).join(".config"),
    };
    Ok(directory.join("teka/config.json"))
}

#[derive(Clone, Copy)]
enum Key<'a> {
    BoxId(&'a str),
    LegacyUrl(&'a str),
}

impl<'a> Key<'a> {
    fn value(self) -> &'a str {
        match self {
            Self::BoxId(value) | Self::LegacyUrl(value) => value,
        }
    }

    fn label(self) -> Result<String> {
        let box_id = match self {
            Self::BoxId(id) => id.to_owned(),
            Self::LegacyUrl(url) => {
                endpoint_hostname(url)?.context("legacy credential URL requires a hostname")?
            }
        };
        Ok(format!("Teka {box_id}"))
    }
}

#[derive(Deserialize, Serialize)]
struct Secret {
    // Keep the endpoint with the secret so editing config cannot redirect a password.
    endpoint: String,
    password: String,
    sn: Option<String>,
}

pub(crate) struct SavedPassword {
    pub password: String,
    pub legacy: bool,
}

impl Config {
    pub(crate) fn password(&self, url: &str) -> Result<Option<SavedPassword>> {
        self.password_with_unlock(url, true)
    }

    fn password_with_unlock(&self, url: &str, allow_unlock: bool) -> Result<Option<SavedPassword>> {
        let Some(box_id) = self.id_for_url(url)? else {
            return Ok(None);
        };
        if let Some(secret) = get(Key::BoxId(box_id), allow_unlock)? {
            let secret: Secret =
                serde_json::from_str(&secret).context("invalid saved box credential")?;
            if secret.endpoint == url {
                return Ok(Some(SavedPassword {
                    password: secret.password,
                    legacy: false,
                }));
            }
        }
        if endpoint_hostname(url)?.is_none() {
            return Ok(None);
        }
        let legacy = get(Key::LegacyUrl(url), allow_unlock)?;
        Ok(legacy.map(|password| SavedPassword {
            password,
            legacy: true,
        }))
    }
}

fn decode_password(bytes: Vec<u8>) -> Result<String> {
    String::from_utf8(bytes).map_err(|_| anyhow!("credential store password is not valid UTF-8"))
}

#[cfg(target_os = "linux")]
fn get(key: Key<'_>, allow_unlock: bool) -> Result<Option<String>> {
    linux_store(key, allow_unlock, |_, item, _| {
        item.map(|item| decode_password(item.get_secret()?))
            .transpose()
    })
}

#[cfg(target_os = "linux")]
fn set(key: Key<'_>, password: Option<&str>, sn: Option<&str>) -> Result<()> {
    let label = key.label()?;
    linux_store(key, false, |collection, item, attrs| {
        let attrs = attrs.into_iter().chain(sn.map(|sn| ("sn", sn))).collect();
        match (item, password.map(str::as_bytes)) {
            (Some(item), Some(secret)) => {
                item.set_secret(secret, "text/plain")?;
                item.set_label(&label)?;
                item.set_attributes(attrs)?;
            }
            (Some(item), None) => item.delete()?,
            (None, Some(secret)) => {
                collection.create_item(&label, attrs, secret, true, "text/plain")?;
            }
            (None, None) => {}
        }
        Ok(())
    })
}

#[cfg(target_os = "linux")]
fn unlock_terminal() -> bool {
    std::io::stdin().is_terminal() && std::io::stderr().is_terminal()
}

#[cfg(target_os = "linux")]
fn linux_store<T>(
    key: Key<'_>,
    allow_unlock: bool,
    operation: impl FnOnce(&Collection<'_>, Option<Item<'_>>, HashMap<&str, &str>) -> Result<T>,
) -> Result<T> {
    if std::env::var_os("DBUS_SESSION_BUS_ADDRESS").is_none()
        && !std::env::var_os("XDG_RUNTIME_DIR")
            .is_some_and(|dir| PathBuf::from(dir).join("bus").exists())
    {
        bail!("Secret Service session bus is unavailable; set TEKA_PASSWORD for automation");
    }
    // The user session bus provides local IPC; credentials stay in the OS keyring.
    // secret_service::Error repeats its zbus source in Display; keep only Display.
    let service = SecretService::connect(EncryptionType::Plain)
        .map_err(|error| anyhow!("Secret Service provider is unavailable: {error}"))?;
    let collection = service
        .get_default_collection()
        .context("Secret Service default collection is unavailable")?;
    let attribute = match key {
        Key::BoxId(_) => "hostname",
        Key::LegacyUrl(_) => "url",
    };
    let attrs = HashMap::from([("service", SERVICE), (attribute, key.value())]);
    let mut items = service.search_items(attrs.clone())?;
    if collection.is_locked()? || !items.locked.is_empty() {
        const LOCKED: &str =
            "Secret Service collection is locked. Rerun this command in a terminal to unlock it";
        ensure!(allow_unlock && unlock_terminal(), LOCKED);
        // Sessions without a PAM login (e.g. WSL2) start the keyring locked.
        crate::build_check::progress(
            "Unlocking the Secret Service keyring; enter its password in the pop-up prompt...",
        );
        if collection.is_locked()? {
            collection.unlock().context(LOCKED)?;
        }
        // unlock_all prompts on "/" and fails when given no items.
        if !items.locked.is_empty() {
            service
                .unlock_all(&items.locked.iter().collect::<Vec<_>>())
                .context(LOCKED)?;
        }
        items = service.search_items(attrs.clone())?;
        ensure!(items.locked.is_empty(), LOCKED);
    }
    ensure!(items.unlocked.len() <= 1, "ambiguous Secret Service match");
    let item = items.unlocked.into_iter().next();
    operation(&collection, item, attrs)
}

#[cfg(target_os = "macos")]
fn get(key: Key<'_>, _allow_unlock: bool) -> Result<Option<String>> {
    let _interaction = SecKeychain::user_interaction_allowed()?
        .then(SecKeychain::disable_user_interaction)
        .transpose()?;
    match SecKeychain::default_for_domain(User)?.find_generic_password(SERVICE, key.value()) {
        Ok((bytes, _)) => Ok(Some(decode_password(bytes.to_vec())?)),
        Err(error) if error.code() == ITEM_NOT_FOUND => Ok(None),
        Err(error) => Err(error).context("credential store is locked or inaccessible"),
    }
}

#[cfg(target_os = "macos")]
fn set(key: Key<'_>, password: Option<&str>, sn: Option<&str>) -> Result<()> {
    let keychain = SecKeychain::default_for_domain(User)?;
    let mut query = ItemSearchOptions::new();
    query
        .keychains(std::slice::from_ref(&keychain))
        .class(ItemClass::generic_password())
        .service(SERVICE)
        .account(key.value());
    if let Some(password) = password {
        keychain
            .set_generic_password(SERVICE, key.value(), password.as_bytes())
            .context("save device credential")?;
        return update_item(
            &query,
            ItemUpdateOptions::new()
                .set_label(key.label()?)
                .set_comment(sn.map(|sn| format!("SN: {sn}")).unwrap_or_default()),
        )
        .context("update device credential metadata");
    }
    match query.delete() {
        Ok(()) => Ok(()),
        Err(error) if error.code() == ITEM_NOT_FOUND => Ok(()),
        Err(error) => Err(error).context("delete device credential"),
    }
}

struct CredentialUpdate {
    box_id: String,
    legacy_urls: BTreeSet<String>,
    secret: Option<Secret>,
    previous_sn: Option<String>,
}

fn edit_config(prepare: impl Fn(&mut Config) -> Result<Vec<CredentialUpdate>>) -> Result<()> {
    #[cfg(target_os = "linux")]
    if unlock_terminal() {
        // A keyring dialog can stay open indefinitely while other commands need config.lock.
        for update in prepare(&mut connections()?)? {
            linux_store(Key::BoxId(&update.box_id), true, |_, _, _| Ok(()))?;
            for url in &update.legacy_urls {
                linux_store(Key::LegacyUrl(url), true, |_, _, _| Ok(()))?;
            }
        }
    }

    let _lock = lock_config()?;
    let mut config = connections()?;
    let updates = prepare(&mut config)?;
    save_with_credentials(&updates, || save_config(&config))
}

fn save_with_credentials(
    updates: &[CredentialUpdate],
    save: impl FnOnce() -> Result<()>,
) -> Result<()> {
    let mut rollback = Vec::new();
    let result = (|| {
        for update in updates {
            let key = Key::BoxId(&update.box_id);
            let old = get(key, false)?;
            let old_sn = old
                .as_deref()
                .map(serde_json::from_str::<Secret>)
                .transpose()?
                .and_then(|secret| secret.sn);
            let encoded = update
                .secret
                .as_ref()
                .map(serde_json::to_string)
                .transpose()?;
            if old.is_some() || encoded.is_some() {
                rollback.push((key, old, old_sn));
                set(
                    key,
                    encoded.as_deref(),
                    update
                        .secret
                        .as_ref()
                        .and_then(|secret| secret.sn.as_deref()),
                )?;
            }
            for url in &update.legacy_urls {
                let key = Key::LegacyUrl(url);
                if let Some(password) = get(key, false)? {
                    rollback.push((key, Some(password), update.previous_sn.clone()));
                    set(key, None, None)?;
                }
            }
        }
        save()
    })();
    if result.is_err() {
        let mut first_error = None;
        for (key, password, sn) in rollback.into_iter().rev() {
            if let Err(error) = set(key, password.as_deref(), sn.as_deref()) {
                first_error.get_or_insert(error);
            }
        }
        if let Some(error) = first_error {
            return result.context(format!("restore previous credential failed: {error}"));
        }
    }
    result
}

pub(crate) fn migrate_password(url: &str, password: &str) -> Result<()> {
    let _lock = lock_config()?;
    let config = connections()?;
    if config
        .password_with_unlock(url, false)?
        .is_some_and(|saved| saved.legacy && saved.password == password)
    {
        let box_id = config
            .id_for_url(url)?
            .context("saved box requires a hostname")?;
        let metadata = &config.boxes[box_id].metadata;
        let secret = Secret {
            endpoint: url.to_owned(),
            password: password.to_owned(),
            sn: metadata.sn.clone(),
        };
        let update = CredentialUpdate {
            box_id: box_id.to_owned(),
            legacy_urls: BTreeSet::from([url.to_owned()]),
            secret: Some(secret),
            previous_sn: metadata.sn.clone(),
        };
        save_with_credentials(&[update], || Ok(()))?;
    }
    Ok(())
}

pub(crate) struct Connection<'a> {
    pub id: String,
    pub url: &'a str,
    pub password: Option<String>,
    pub metadata: &'a Metadata,
}

pub(crate) fn save_selection(selection: &[Connection<'_>]) -> Result<()> {
    edit_config(|config| prepare_selection(config, selection))
}

fn prepare_selection(
    config: &mut Config,
    selection: &[Connection<'_>],
) -> Result<Vec<CredentialUpdate>> {
    let mut selected = BTreeSet::new();
    let mut updates = Vec::new();
    for Connection {
        id,
        url,
        password,
        metadata,
    } in selection
    {
        let box_id = parse_box_id(id)?;
        ensure!(
            endpoint_hostname(url)?.is_none_or(|host| host == box_id),
            "box ID must match the URL hostname"
        );
        config.check_target(&box_id, url)?;
        selected.insert(box_id.clone());
        let previous = config.boxes.get(&box_id);
        let previous_sn = previous.and_then(|record| record.metadata.sn.clone());
        let mut legacy_urls = previous
            .map(|record| record.legacy_urls.clone())
            .unwrap_or_default();
        if let Some(previous) = previous.filter(|record| record.url != *url) {
            if endpoint_hostname(&previous.url)?.is_some() {
                legacy_urls.insert(previous.url.clone());
            }
        }
        let record = config
            .records_mut()?
            .entry(box_id.clone())
            .or_insert_with(|| json!({}));
        if !record.is_object() {
            *record = json!({});
        }
        record["url"] = json!(url);
        record["selected"] = json!(true);
        record["pn"] = json!(metadata.pn);
        record["sn"] = json!(metadata.sn);
        if let Some(password) = password {
            record.as_object_mut().unwrap().remove("legacy_urls");
            if endpoint_hostname(url)?.is_some() {
                legacy_urls.insert((*url).to_owned());
            }
            updates.push(CredentialUpdate {
                box_id,
                legacy_urls,
                secret: Some(Secret {
                    endpoint: (*url).to_owned(),
                    password: password.clone(),
                    sn: metadata.sn.clone(),
                }),
                previous_sn,
            });
        } else {
            legacy_urls.remove(*url);
            if !legacy_urls.is_empty() || record.get("legacy_urls").is_some() {
                record["legacy_urls"] = json!(legacy_urls);
            }
        }
    }
    let deselected: Vec<_> = config
        .boxes
        .iter()
        .filter(|(hostname, record)| record.selected && !selected.contains(*hostname))
        .map(|(hostname, _)| hostname.clone())
        .collect();
    let records = config.records_mut()?;
    for hostname in deselected {
        records.get_mut(&hostname).unwrap()["selected"] = json!(false);
    }

    Ok(updates)
}

pub(crate) fn forget_connection(url: &str) -> Result<()> {
    edit_config(|config| Ok(vec![prepare_forget(config, url)?]))
}

fn prepare_forget(config: &mut Config, url: &str) -> Result<CredentialUpdate> {
    let box_id = config
        .id_for_url(url)?
        .context("saved box changed; retry forget")?
        .to_owned();
    let record = config
        .boxes
        .remove(&box_id)
        .filter(|record| record.url == url)
        .context("saved box changed; retry forget")?;
    config.records_mut()?.remove(&box_id);
    let mut legacy_urls = record.legacy_urls;
    if endpoint_hostname(&record.url)?.is_some() {
        legacy_urls.insert(record.url);
    }
    Ok(CredentialUpdate {
        box_id,
        legacy_urls,
        secret: None,
        previous_sn: record.metadata.sn,
    })
}
