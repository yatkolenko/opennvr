//! Optional Web Push. The recorder writes only the local incident log. A
//! separate reader starts at the current high-water mark, coalesces alerts per
//! registered browser and never waits on the network with the database locked.
use crate::store::{Store, id, now, private_file, valid_id};
use aes_gcm::{
    Aes128Gcm, KeyInit,
    aead::{Aead, Payload},
};
use anyhow::{Result, ensure};
use axum::http::StatusCode as Code;
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD as B64};
use chacha20poly1305::XChaCha20Poly1305;
use futures_util::{StreamExt, stream};
use hkdf::Hkdf;
use p256::{
    PublicKey, SecretKey,
    ecdh::diffie_hellman,
    ecdsa::{Signature, SigningKey, signature::Signer},
    elliptic_curve::sec1::ToEncodedPoint,
};
use rand::{RngCore, rngs::OsRng};
use rusqlite::OptionalExtension;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, VecDeque},
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    os::unix::fs::OpenOptionsExt,
    sync::{Arc, Mutex, Weak},
    time::{Duration, Instant},
};
use url::Url;

const KINDS: [&str; 6] = ["motion", "offline", "online", "stalled", "auth", "storage"];
const MAX_DEVICES: usize = 64;
const REGISTRY: &str = "secrets/webpush.bin";
const AAD: &[u8] = b"OpenNVR Web Push subscriptions v1";

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "lowercase", deny_unknown_fields)]
pub enum Command {
    Subscribe(Box<Settings>),
    Unsubscribe { id: String },
    Test { id: String },
}

#[derive(Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Settings {
    subscription: Subscription,
    cameras: Vec<String>,
    types: Vec<String>,
    start: String,
    end: String,
    zone: String,
}

#[derive(Clone, Serialize, Deserialize, PartialEq)]
struct Subscription {
    endpoint: String,
    keys: Keys,
}

#[derive(Clone, Serialize, Deserialize, PartialEq)]
struct Keys {
    p256dh: String,
    auth: String,
}

impl Keys {
    fn decode(&self) -> Option<(PublicKey, [u8; 16])> {
        let public = B64.decode(&self.p256dh).ok()?;
        if public.len() != 65 || public[0] != 4 {
            return None;
        }
        let auth = B64.decode(&self.auth).ok()?.try_into().ok()?;
        Some((PublicKey::from_sec1_bytes(&public).ok()?, auth))
    }
}

fn endpoint(raw: &str) -> Option<Url> {
    if raw.len() > 4096 || raw.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return None;
    }
    let url = Url::parse(raw).ok()?;
    if url.scheme() != "https"
        || url.port().is_some()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.fragment().is_some()
        || url.path() == "/"
    {
        return None;
    }
    let host = url.domain()?;
    let allowed = match host {
        "fcm.googleapis.com" => {
            url.path().starts_with("/fcm/send/") || url.path().starts_with("/wp/")
        }
        "updates.push.services.mozilla.com" => url.path().starts_with("/wpush/"),
        _ => host.ends_with(".push.apple.com") || host.ends_with(".notify.windows.com"),
    };
    allowed.then_some(url)
}

fn minutes(hm: &str) -> Option<i16> {
    let (h, m) = hm.split_once(':')?;
    if h.len() != 2 || m.len() != 2 || !h.bytes().chain(m.bytes()).all(|d| d.is_ascii_digit()) {
        return None;
    }
    let (h, m) = (h.parse::<i16>().ok()?, m.parse::<i16>().ok()?);
    (h < 24 && m < 60).then_some(h * 60 + m)
}

impl Settings {
    fn valid(&self) -> bool {
        self.cameras.len() <= 64
            && self.cameras.iter().all(|c| valid_id(c))
            && self.types.len() <= KINDS.len()
            && self.types.iter().all(|kind| KINDS.contains(&kind.as_str()))
            && self.zone.len() <= 100
            && jiff::tz::TimeZone::get(&self.zone).is_ok()
            && [&self.start, &self.end]
                .iter()
                .all(|s| s.is_empty() || minutes(s).is_some())
            && endpoint(&self.subscription.endpoint).is_some()
            && self.subscription.keys.decode().is_some()
    }

    fn quiet(&self, utc_ms: i64) -> bool {
        let (Some(start), Some(end)) = (minutes(&self.start), minutes(&self.end)) else {
            return false;
        };
        let Ok(at) = jiff::Timestamp::from_millisecond(utc_ms).and_then(|t| t.in_tz(&self.zone))
        else {
            return true;
        };
        let t = i16::from(at.hour()) * 60 + i16::from(at.minute());
        if start > end {
            t >= start || t < end
        } else {
            t >= start && t < end
        }
    }
}

#[derive(Clone, Serialize, Deserialize, PartialEq)]
struct Device {
    id: String,
    owner: String,
    account: String,
    since: i64,
    settings: Settings,
}

impl Device {
    fn accepts(&self, notice: &Notice) -> bool {
        notice.start >= self.since
            && self.settings.cameras.contains(&notice.camera)
            && self.settings.types.contains(&notice.kind)
            && !self.settings.quiet(notice.start)
    }
}

// Re-check current permissions before each send, including after a retry.
// Bind devices to the current account incarnation if a login name is reused.
fn account(store: &Store, name: &str, cameras: &[String]) -> Option<String> {
    let (hash, admin, list): (String, bool, String) = store
        .conn()
        .query_row(
            "SELECT hash,admin,cameras FROM users WHERE name=?",
            [name],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .ok()?;
    let allowed: Vec<String> = serde_json::from_str(&list).ok()?;
    (admin || cameras.iter().all(|c| allowed.contains(c))).then(|| B64.encode(Sha256::digest(hash)))
}

pub struct Push(Arc<Inner>);
struct Inner {
    store: Arc<Store>,
    client: reqwest::Client,
    signing: SigningKey,
    cipher: XChaCha20Poly1305,
    devices: Mutex<Vec<Device>>,
    tests: Mutex<VecDeque<Instant>>,
    storage: Arc<tokio::sync::Semaphore>,
}

impl Push {
    pub(crate) fn registry_present(store: &Store) -> bool {
        store.root.join(REGISTRY).try_exists().unwrap_or(true)
    }

    pub fn start(store: Arc<Store>) -> Result<Self> {
        let cursor = Cursor::new(&store)?;
        let inner = Arc::new(Inner::load(store)?);
        tokio::spawn(worker(Arc::downgrade(&inner), cursor));
        Ok(Self(inner))
    }

    pub async fn info(&self, user: &str, device: Option<&str>) -> Result<Value, Code> {
        let owner = user.to_owned();
        let device = device.map(str::to_owned);
        // A save can hold the device list while flushing the encrypted file.
        // Neither the DB lookup nor this lock may block a network worker.
        self.0.blocking(move |inner| {
            let identity = account(&inner.store, &owner, &[]).ok_or(Code::FORBIDDEN)?;
            let devices = inner.devices.lock().unwrap();
            let mut total = 0;
            let mut apple = 0;
            let mut registered = device.as_ref().map(|_| false);
            for d in devices.iter().filter(|d| d.owner == owner && d.account == identity) {
                total += 1;
                if endpoint(&d.settings.subscription.endpoint)
                    .is_some_and(|url| url.domain().is_some_and(|s| s.ends_with(".push.apple.com"))) {
                    apple += 1;
                }
                if device.as_ref() == Some(&d.id) {
                    registered = Some(true);
                }
            }
            // These are stored subscriptions, never a delivery receipt.
            Ok(json!({"key":public_key(&inner.signing),"total":total,"apple":apple,"registered":registered}))
        }).await
    }

    pub fn revoke(&self, user: &str) -> Result<()> {
        self.0.remove(user, None).map(|_| ())
    }

    pub async fn update(&self, user: &str, command: Command) -> Result<Value, Code> {
        let inner = &self.0;
        let user = user.to_owned();
        match command {
            Command::Subscribe(settings) => {
                inner
                    .blocking(move |inner| {
                        let user = user.as_str();
                        if !settings.valid() {
                            return Err(Code::BAD_REQUEST);
                        }
                        let identity = account(&inner.store, user, &settings.cameras)
                            .ok_or(Code::FORBIDDEN)?;
                        let mut devices = inner.devices.lock().unwrap();
                        let mut next = devices.clone();
                        let sub = &settings.subscription;
                        let mut device_id = id();
                        if let Some(old) = next
                            .iter()
                            .find(|d| d.settings.subscription.endpoint == sub.endpoint)
                        {
                            if old.settings.subscription.keys != sub.keys {
                                return Err(Code::CONFLICT);
                            }
                            if old.owner == user && old.account == identity {
                                if old.settings == *settings {
                                    return Ok(json!({"id":old.id}));
                                }
                                device_id.clone_from(&old.id);
                            }
                        }
                        next.retain(|d| d.settings.subscription.endpoint != sub.endpoint);
                        if next.len() >= MAX_DEVICES
                            || next.iter().filter(|d| d.owner == user).count() >= 8
                        {
                            return Err(Code::TOO_MANY_REQUESTS);
                        }
                        next.push(Device {
                            id: device_id.clone(),
                            owner: user.into(),
                            account: identity,
                            since: now(),
                            settings: *settings,
                        });
                        inner.save(&next).map_err(|_| Code::SERVICE_UNAVAILABLE)?;
                        *devices = next;
                        Ok(json!({"id":device_id}))
                    })
                    .await
            }
            Command::Unsubscribe { id } => {
                inner
                    .blocking(move |inner| {
                        let user = user.as_str();
                        if !inner
                            .remove(user, Some(&id))
                            .map_err(|_| Code::SERVICE_UNAVAILABLE)?
                        {
                            return Err(Code::NOT_FOUND);
                        }
                        Ok(json!({}))
                    })
                    .await
            }
            Command::Test { id } => {
                let device = inner
                    .blocking(move |inner| {
                        let device = inner
                            .devices
                            .lock()
                            .unwrap()
                            .iter()
                            .find(|d| d.id == id && d.owner == user)
                            .cloned()
                            .ok_or(Code::NOT_FOUND)?;
                        {
                            let mut recent = inner.tests.lock().unwrap();
                            recent.retain(|t| t.elapsed() < Duration::from_secs(60));
                            if recent.len() >= 8 {
                                return Err(Code::TOO_MANY_REQUESTS);
                            }
                            recent.push_back(Instant::now());
                        }
                        Ok(device)
                    })
                    .await?;
                match inner.send(&device, None).await {
                    Delivery::Sent => Ok(json!({})),
                    Delivery::Gone => Err(Code::GONE),
                    Delivery::Retry(status) => Err(status),
                }
            }
        }
    }
}

impl Inner {
    // Limit subscription changes and delivery checks independently of video
    // recording. A failed or slow push service must not consume API slots.
    async fn blocking<T: Send + 'static>(
        self: &Arc<Self>,
        job: impl FnOnce(&Self) -> Result<T, Code> + Send + 'static,
    ) -> Result<T, Code> {
        let permit = self
            .storage
            .clone()
            .try_acquire_owned()
            .map_err(|_| Code::SERVICE_UNAVAILABLE)?;
        let inner = self.clone();
        tokio::task::spawn_blocking(move || {
            let _permit = permit;
            job(&inner)
        })
        .await
        .map_err(|_| Code::SERVICE_UNAVAILABLE)?
    }

    fn load(store: Arc<Store>) -> Result<Self> {
        let mut key = Vec::new();
        private_file(&store.root.join("device.key"))?
            .take(33)
            .read_to_end(&mut key)?;
        ensure!(key.len() == 32);
        // Separate domains for the VAPID signing scalar and encrypted registry.
        let kdf = Hkdf::<Sha256>::new(None, &key);
        let mut bytes = [0; 32];
        kdf.expand(b"OpenNVR Web Push encryption v1", &mut bytes)
            .unwrap();
        let cipher = XChaCha20Poly1305::new((&bytes).into());
        let signing = (0u8..=255)
            .find_map(|i| {
                kdf.expand_multi_info(&[b"OpenNVR Web Push VAPID v1", &[i]], &mut bytes)
                    .ok()?;
                SigningKey::from_slice(&bytes).ok()
            })
            .ok_or_else(|| anyhow::anyhow!("push key unavailable"))?;
        let path = store.root.join(REGISTRY);
        let devices: Vec<Device> = if path.try_exists()? {
            let mut blob = Vec::new();
            private_file(&path)?
                .take(1024 * 1024)
                .read_to_end(&mut blob)?;
            ensure!(blob.len() >= 40);
            let data = cipher
                .decrypt(
                    blob[..24].into(),
                    Payload {
                        msg: &blob[24..],
                        aad: AAD,
                    },
                )
                .map_err(|_| anyhow::anyhow!("invalid push registry"))?;
            serde_json::from_slice(&data)?
        } else {
            vec![]
        };
        ensure!(devices.len() <= MAX_DEVICES && devices.iter().all(|d| d.settings.valid()));
        let client = reqwest::Client::builder()
            .https_only(true)
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(6))
            .pool_max_idle_per_host(1)
            .build()?;
        Ok(Self {
            store,
            client,
            signing,
            cipher,
            devices: Mutex::new(devices),
            tests: Mutex::default(),
            storage: Arc::new(tokio::sync::Semaphore::new(4)),
        })
    }

    fn save(&self, devices: &[Device]) -> Result<()> {
        let dir = self.store.root.join("secrets");
        ensure!(self.store.ready() && !dir.is_symlink() && dir.is_dir());
        let mut nonce = [0; 24];
        OsRng.fill_bytes(&mut nonce);
        let sealed = self
            .cipher
            .encrypt(
                (&nonce).into(),
                Payload {
                    msg: &serde_json::to_vec(devices)?,
                    aad: AAD,
                },
            )
            .map_err(|_| anyhow::anyhow!("push settings unavailable"))?;
        let temp = dir.join(id());
        let mut file = OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(&temp)?;
        file.write_all(&nonce)?;
        file.write_all(&sealed)?;
        file.sync_all()?;
        fs::rename(temp, self.store.root.join(REGISTRY))?;
        File::open(dir)?.sync_all()?;
        Ok(())
    }

    fn remove(&self, owner: &str, device_id: Option<&str>) -> Result<bool> {
        let mut devices = self.devices.lock().unwrap();
        let mut next = devices.clone();
        next.retain(|d| d.owner != owner || device_id.is_some_and(|id| id != d.id));
        if next.len() == devices.len() {
            return Ok(false);
        }
        self.save(&next)?;
        *devices = next;
        Ok(true)
    }

    // Resolve only the display name after rechecking access. Retries pick up
    // a camera rename without ever loading its connection details.
    fn prepare(
        &self,
        device: &Device,
        pending: Option<&Pending>,
        utc_ms: i64,
    ) -> Result<Option<(Value, u64)>, Code> {
        let registered = self.devices.lock().unwrap().contains(device);
        if !registered
            || account(&self.store, &device.owner, &device.settings.cameras).as_ref()
                != Some(&device.account)
        {
            return Ok(None);
        }
        let Some(pending) = pending else {
            return Ok(Some((json!({"kind":"test"}), 30)));
        };
        if !pending.applies(device) {
            return Ok(None);
        }
        let name: Option<String> = self
            .store
            .conn()
            .query_row(
                "SELECT json_extract(config, '$.name') FROM cameras WHERE id=?",
                [&pending.latest.camera],
                |r| r.get(0),
            )
            .optional()
            .map_err(|_| Code::SERVICE_UNAVAILABLE)?;
        Ok(name.map(|name| pending.message(utc_ms, &device.settings.zone, &name)))
    }

    async fn send(self: &Arc<Self>, device: &Device, pending: Option<Pending>) -> Delivery {
        let expected = device.clone();
        let prepared = self
            .blocking(move |inner| inner.prepare(&expected, pending.as_ref(), now()))
            .await;
        let (body, ttl) = match prepared {
            Ok(Some(message)) => message,
            Ok(None) => return Delivery::Gone,
            Err(_) => return Delivery::Retry(Code::SERVICE_UNAVAILABLE),
        };
        let subscription = &device.settings.subscription;
        let Some(url) = endpoint(&subscription.endpoint) else {
            return Delivery::Gone;
        };
        let Some((peer, auth)) = subscription.keys.decode() else {
            return Delivery::Gone;
        };
        let mut salt = [0; 16];
        OsRng.fill_bytes(&mut salt);
        let Some(payload) = seal(
            &peer,
            &auth,
            SecretKey::random(&mut OsRng),
            salt,
            body.to_string().into_bytes(),
        ) else {
            return Delivery::Gone;
        };
        let token = vapid(&self.signing, &url, now() / 1000);
        let sent = self
            .client
            .post(url)
            .header("Authorization", token)
            .header("Content-Encoding", "aes128gcm")
            .header("Content-Type", "application/octet-stream")
            .header("TTL", ttl)
            .body(payload)
            .send()
            .await;
        let delivery = match sent {
            Ok(r) => Delivery::from_status(r.status()),
            Err(_) => Delivery::Retry(Code::SERVICE_UNAVAILABLE),
        };
        if matches!(delivery, Delivery::Gone) {
            let owner = device.owner.clone();
            let id = device.id.clone();
            let _ = self
                .blocking(move |inner| {
                    inner
                        .remove(&owner, Some(&id))
                        .map_err(|_| Code::SERVICE_UNAVAILABLE)
                })
                .await;
        }
        delivery
    }
}

fn public_key(key: &SigningKey) -> String {
    B64.encode(key.verifying_key().to_encoded_point(false))
}

// RFC 8292 section 2.1 makes the operator contact optional. Never infer one
// from a camera, the NAS address or the project maintainer's identity.
fn valid_contact(contact: &str) -> bool {
    if contact.len() > 512 || contact.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return false;
    }
    let Ok(url) = Url::parse(contact) else {
        return false;
    };
    if url.query().is_some() || url.fragment().is_some() {
        return false;
    }
    let domain = match url.scheme() {
        "https" if url.username().is_empty() && url.password().is_none() => url.domain(),
        "mailto" if !url.has_host() => url
            .path()
            .split_once('@')
            .filter(|(name, _)| !name.is_empty())
            .map(|(_, domain)| domain),
        _ => None,
    };
    domain.is_some_and(|d| {
        d.contains('.')
            && d.split('.').all(|label| {
                !label.is_empty()
                    && label
                        .bytes()
                        .all(|c| c.is_ascii_alphanumeric() || c == b'-')
            })
    })
}

// RFC 8292. Deterministic ES256 and six-hour windows reuse the same token for
// each origin without a persistent token cache. Expiry is at most 12 hours.
fn vapid(key: &SigningKey, url: &Url, seconds: i64) -> String {
    let header = B64.encode(br#"{"alg":"ES256","typ":"JWT"}"#);
    let mut claims =
        json!({"aud":url.origin().ascii_serialization(),"exp":(seconds / 21600 + 2)*21600});
    if let Ok(contact) = std::env::var("OPENNVR_PUSH_CONTACT")
        && valid_contact(&contact)
    {
        claims["sub"] = Value::String(contact);
    }
    let unsigned = format!("{header}.{}", B64.encode(claims.to_string()));
    let signature: Signature = key.sign(unsigned.as_bytes());
    format!(
        "vapid t={unsigned}.{}, k={}",
        B64.encode(signature.to_bytes()),
        public_key(key)
    )
}

// RFC 8291 and RFC 8188 single-record aes128gcm content coding.
fn seal(
    peer: &PublicKey,
    auth: &[u8; 16],
    sender: SecretKey,
    salt: [u8; 16],
    mut data: Vec<u8>,
) -> Option<Vec<u8>> {
    if data.len() > 3993 {
        return None;
    }
    let public = sender.public_key().to_encoded_point(false);
    let shared = diffie_hellman(sender.to_nonzero_scalar(), peer.as_affine());
    let mut ikm = [0; 32];
    Hkdf::<Sha256>::new(Some(auth), shared.raw_secret_bytes())
        .expand_multi_info(
            &[
                b"WebPush: info\0",
                peer.to_encoded_point(false).as_bytes(),
                public.as_bytes(),
            ],
            &mut ikm,
        )
        .ok()?;
    let kdf = Hkdf::<Sha256>::new(Some(&salt), &ikm);
    let (mut key, mut nonce) = ([0; 16], [0; 12]);
    kdf.expand(b"Content-Encoding: aes128gcm\0", &mut key)
        .ok()?;
    kdf.expand(b"Content-Encoding: nonce\0", &mut nonce).ok()?;
    data.push(2);
    let encrypted = Aes128Gcm::new((&key).into())
        .encrypt((&nonce).into(), data.as_ref())
        .ok()?;
    let mut body = salt.to_vec();
    body.extend_from_slice(&4096u32.to_be_bytes());
    body.push(65);
    body.extend_from_slice(public.as_bytes());
    body.extend(encrypted);
    Some(body)
}

#[derive(Debug, PartialEq)]
enum Delivery {
    Sent,
    Gone,
    Retry(Code),
}

impl Delivery {
    // Expose only fixed categories. Never forward a provider's error body,
    // which can contain device identifiers or parts of the endpoint.
    fn from_status(status: Code) -> Self {
        match status {
            s if s.is_success() => Self::Sent,
            Code::GONE | Code::NOT_FOUND => Self::Gone,
            Code::TOO_MANY_REQUESTS => Self::Retry(Code::TOO_MANY_REQUESTS),
            s if s.is_client_error() => Self::Retry(Code::BAD_GATEWAY),
            _ => Self::Retry(Code::SERVICE_UNAVAILABLE),
        }
    }
}

#[derive(Clone, Serialize)]
struct Notice {
    camera: String,
    kind: String,
    start: i64,
}

struct Cursor {
    last: i64,
    gaps: HashMap<String, i64>,
}

impl Cursor {
    fn new(store: &Store) -> Result<Self> {
        let db = store.conn();
        let last = db.query_row("SELECT coalesce(max(id),0) FROM events", [], |row| {
            row.get(0)
        })?;
        // Camera workers can observe an outage while the API starts up. Do
        // not replay its start, but track its eventual return to service.
        let mut stmt = db.prepare("SELECT camera,id FROM events WHERE id>? AND end IS NULL AND kind IN ('offline','auth','stalled') ORDER BY id")?;
        let gaps = stmt
            .query_map([last - 256], |row| Ok((row.get(0)?, row.get(1)?)))?
            .collect::<Result<_, _>>()?;
        Ok(Self { last, gaps })
    }

    fn poll(&mut self, store: &Store) -> Result<Vec<Notice>> {
        let db = store.conn();
        let mut stmt = db.prepare_cached(
            "SELECT id,camera,kind,start FROM events WHERE id>? ORDER BY id LIMIT 128",
        )?;
        let mut rows = stmt.query([self.last])?;
        let mut notices = Vec::new();
        let mut count = 0;
        while let Some(row) = rows.next()? {
            self.last = row.get(0)?;
            count += 1;
            let event = Notice {
                camera: row.get(1)?,
                kind: row.get(2)?,
                start: row.get(3)?,
            };
            if matches!(event.kind.as_str(), "offline" | "auth" | "stalled") {
                self.gaps.insert(event.camera.clone(), self.last);
            }
            if KINDS.contains(&event.kind.as_str()) {
                notices.push(event);
            }
        }
        // A gap changes in place on reconnect. Check only the tracked row
        // IDs, never scan an archive accumulated over months.
        if count < 128 {
            let mut closed = db.prepare_cached(
                "SELECT e.end, coalesce(json_extract(c.config, '$.paused'), 0)
                 FROM events e JOIN cameras c ON c.id=e.camera
                 WHERE e.id=? AND e.end IS NOT NULL",
            )?;
            self.gaps.retain(|camera, id| {
                if let Ok((start, paused)) =
                    closed.query_row([*id], |row| Ok((row.get(0)?, row.get::<_, bool>(1)?)))
                {
                    // Pausing ends the outage without receiving a frame.
                    if paused {
                        return false;
                    }
                    notices.push(Notice {
                        camera: camera.clone(),
                        kind: "online".into(),
                        start,
                    });
                    return false;
                }
                true
            });
        }
        Ok(notices)
    }
}

#[derive(Clone)]
struct Pending {
    since: i64,
    latest: Notice,
    count: u32,
    due: Instant,
    failures: u32,
}

impl Pending {
    fn applies(&self, device: &Device) -> bool {
        device.since == self.since && device.accepts(&self.latest)
    }

    fn message(&self, utc_ms: i64, zone: &str, name: &str) -> (Value, u64) {
        let mut event = json!(self.latest);
        event["name"] = json!(name);
        let age = utc_ms.saturating_sub(self.latest.start);
        if self.count > 1 || !(0..30_000).contains(&age) {
            (
                json!({"kind":"summary","count":self.count,"zone":zone,"latest":event}),
                30,
            )
        } else {
            event["zone"] = json!(zone);
            (event, ((30_000 - age) as u64 / 1000).max(1))
        }
    }
}

#[derive(Default)]
struct Queue {
    pending: HashMap<String, Pending>,
    recent: HashMap<String, HashMap<(String, String), Instant>>,
}

impl Queue {
    fn collect(&mut self, devices: &[Device], notices: Vec<Notice>) {
        self.pending
            .retain(|id, p| devices.iter().any(|d| d.id == *id && p.applies(d)));
        // A camera's recent motion on another device must not suppress the
        // first event after registration or the end of quiet hours.
        self.recent
            .retain(|id, _| devices.iter().any(|d| d.id == *id));
        for device in devices {
            let recent = self.recent.entry(device.id.clone()).or_default();
            recent.retain(|_, t| t.elapsed() < Duration::from_secs(30));
            for n in &notices {
                if !device.accepts(n) {
                    continue;
                }
                let key = (n.camera.clone(), n.kind.clone());
                if recent.contains_key(&key) {
                    continue;
                }
                recent.insert(key, Instant::now());
                self.pending
                    .entry(device.id.clone())
                    .and_modify(|p| {
                        p.count = p.count.saturating_add(1);
                        if n.start >= p.latest.start {
                            p.latest.clone_from(n);
                        }
                    })
                    .or_insert_with(|| Pending {
                        since: device.since,
                        latest: n.clone(),
                        count: 1,
                        due: Instant::now(),
                        failures: 0,
                    });
            }
        }
    }

    fn complete(&mut self, id: &str, result: Delivery) {
        if let Delivery::Retry(_) = result {
            if let Some(p) = self.pending.get_mut(id) {
                let seconds = (5u64 << p.failures.min(4)).min(60);
                p.due = Instant::now() + Duration::from_secs(seconds);
                p.failures = p.failures.saturating_add(1);
            }
        } else {
            self.pending.remove(id);
        }
    }
}

async fn worker(weak: Weak<Inner>, mut cursor: Cursor) {
    let mut queue = Queue::default();
    loop {
        tokio::time::sleep(Duration::from_secs(2)).await;
        let Some(inner) = weak.upgrade() else {
            break;
        };
        // One poll at a time, independent of any stalled HTTP deliveries.
        let reader = inner.clone();
        let Ok((next, devices, notices)) = tokio::task::spawn_blocking(move || {
            let devices = reader.devices.lock().unwrap().clone();
            let notices = cursor.poll(&reader.store);
            (cursor, devices, notices)
        })
        .await
        else {
            break;
        };
        cursor = next;
        let Ok(notices) = notices else { continue };
        queue.collect(&devices, notices);
        let mut due = Vec::new();
        for d in devices {
            if let Some(p) = queue.pending.get(&d.id)
                && p.due <= Instant::now()
            {
                due.push((p.due, d));
            }
        }
        // Keep at most four requests in flight. One failed delivery occupies
        // a single coalescing slot per device, regardless of outage duration.
        due.sort_by_key(|(when, _)| *when);
        let jobs: Vec<_> = due
            .into_iter()
            .take(4)
            .map(|(_, device)| {
                let pending = queue.pending[&device.id].clone();
                let inner = inner.clone();
                async move {
                    let result = if device.settings.quiet(now()) {
                        Delivery::Gone
                    } else {
                        inner.send(&device, Some(pending)).await
                    };
                    (device.id, result)
                }
            })
            .collect();
        let mut results = stream::iter(jobs).buffer_unordered(4);
        while let Some((id, result)) = results.next().await {
            queue.complete(&id, result);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use p256::ecdsa::signature::Verifier;
    use std::os::unix::fs::PermissionsExt;

    fn store() -> (tempfile::TempDir, Arc<Store>) {
        let dir = tempfile::Builder::new()
            .permissions(fs::Permissions::from_mode(0o700))
            .tempdir()
            .unwrap();
        let db = Arc::new(Store::open(dir.path()).unwrap());
        (dir, db)
    }

    fn settings(camera: &str) -> Settings {
        Settings {
            subscription: Subscription {
                endpoint: "https://fcm.googleapis.com/fcm/send/synthetic".into(),
                keys: Keys {
                    p256dh: B64.encode(
                        SecretKey::random(&mut OsRng)
                            .public_key()
                            .to_encoded_point(false),
                    ),
                    auth: B64.encode([42; 16]),
                },
            },
            cameras: vec![camera.into()],
            types: vec!["motion".into(), "offline".into(), "online".into()],
            start: String::new(),
            end: String::new(),
            zone: "UTC".into(),
        }
    }

    #[test]
    fn push_endpoint_is_confined_to_https_browser_services() {
        for url in [
            "https://updates.push.services.mozilla.com/wpush/v2/synthetic",
            "https://web.push.apple.com/synthetic",
            "https://example.notify.windows.com/synthetic",
            "https://fcm.googleapis.com/fcm/send/synthetic",
        ] {
            assert!(endpoint(url).is_some());
        }
        for url in [
            "http://web.push.apple.com/synthetic",
            "https://web.push.apple.com:444/synthetic",
            "https://web.push.apple.com.example.invalid/synthetic",
            "https://example.invalid@web.push.apple.com/synthetic",
            "https://web.push.apple.com@localhost/synthetic",
            "https://fcm.googleapis.com/unrelated",
            "https://localhost/synthetic",
        ] {
            assert!(endpoint(url).is_none());
        }
        let mut s = settings(&id());
        assert!(s.valid());
        s.subscription.keys.p256dh = B64.encode([0; 65]);
        assert!(!s.valid());
    }

    #[test]
    fn provider_outcomes_distinguish_expired_subscriptions_from_request_errors() {
        assert_eq!(Delivery::from_status(Code::CREATED), Delivery::Sent);
        for code in [Code::NOT_FOUND, Code::GONE] {
            assert_eq!(Delivery::from_status(code), Delivery::Gone);
        }
        for code in [Code::BAD_REQUEST, Code::UNAUTHORIZED, Code::FORBIDDEN] {
            assert_eq!(
                Delivery::from_status(code),
                Delivery::Retry(Code::BAD_GATEWAY)
            );
        }
        assert_eq!(
            Delivery::from_status(Code::TOO_MANY_REQUESTS),
            Delivery::Retry(Code::TOO_MANY_REQUESTS)
        );
        assert_eq!(
            Delivery::from_status(Code::INTERNAL_SERVER_ERROR),
            Delivery::Retry(Code::SERVICE_UNAVAILABLE)
        );
    }

    #[test]
    fn optional_contact_accepts_only_operator_contact_uris() {
        assert!(valid_contact("https://example.invalid/contact"));
        assert!(valid_contact("mailto:admin@example.invalid"));
        for invalid in [
            "mailto:",
            "mailto:user@localhost",
            "https://",
            "https://localhost",
            "https://user@example.invalid",
            "https://example.invalid/?access=synthetic",
        ] {
            assert!(!valid_contact(invalid));
        }
    }

    #[test]
    fn encrypted_record_matches_independent_crypto_implementation() {
        // SHA-256 reference computed separately with Node's createECDH,
        // hkdfSync and aes-128-gcm using these synthetic input bytes.
        let sender = SecretKey::from_slice(&[7; 32]).unwrap();
        let peer = SecretKey::from_slice(&[11; 32]).unwrap().public_key();
        let packet = seal(
            &peer,
            &[0x33; 16],
            sender,
            [0x45; 16],
            b"synthetic".to_vec(),
        )
        .unwrap();
        assert_eq!(
            format!("{:x}", Sha256::digest(packet)),
            "adaf23d19317901d256d2d1e2880ef68dce6500fd9ebab424aa22fdda9d53ed0"
        );
    }

    #[test]
    fn vapid_token_has_valid_origin_expiry_and_signature() {
        let signing = SigningKey::random(&mut OsRng);
        let url = Url::parse("https://example.invalid/opaque").unwrap();
        let token = vapid(&signing, &url, 100000);
        assert_eq!(token, vapid(&signing, &url, 100060));
        let jwt = token
            .strip_prefix("vapid t=")
            .unwrap()
            .split_once(", k=")
            .unwrap()
            .0;
        let (signed, sig) = jwt.rsplit_once('.').unwrap();
        let signature = Signature::from_slice(&B64.decode(sig).unwrap()).unwrap();
        signing
            .verifying_key()
            .verify(signed.as_bytes(), &signature)
            .unwrap();
        let claims: Value =
            serde_json::from_slice(&B64.decode(signed.split_once('.').unwrap().1).unwrap())
                .unwrap();
        assert_eq!(claims["aud"], "https://example.invalid");
        assert!((100001..=186400).contains(&claims["exp"].as_i64().unwrap()));
    }

    #[test]
    fn quiet_hours_apply_to_local_time_across_midnight() {
        let mut s = settings(&id());
        s.start = "22:30".into();
        s.end = "06:15".into();
        assert!(s.quiet(0));
        assert!(s.quiet(22500000 - 1));
        assert!(!s.quiet(22500000));
        assert!(s.quiet(81000000));
        assert!(!s.quiet(81000000 - 1));
        s.zone = "Invalid/Zone".into();
        assert!(!s.valid());
        s.start = "25:00".into();
        s.zone = "UTC".into();
        assert!(!s.valid());
    }

    #[test]
    fn cursor_skips_history_then_tracks_gap_closures_once() {
        let (_dir, db) = store();
        let camera = id();
        db.conn()
            .execute(
                "INSERT INTO cameras(id,config,secret,priority,days) VALUES(?, '{}','',0,0)",
                [&camera],
            )
            .unwrap();
        db.start_event(&camera, "motion", 1).unwrap();
        let mut cursor = Cursor::new(&db).unwrap();
        assert!(cursor.poll(&db).unwrap().is_empty());
        let gap = db.start_event(&camera, "offline", 2).unwrap();
        assert_eq!(cursor.poll(&db).unwrap()[0].kind, "offline");
        let mut cursor = Cursor::new(&db).unwrap();
        assert!(cursor.poll(&db).unwrap().is_empty());
        db.end_event(gap, 3).unwrap();
        let notices = cursor.poll(&db).unwrap();
        assert_eq!(notices.len(), 1);
        assert_eq!(notices[0].kind, "online");
        assert_eq!(notices[0].start, 3);
        assert!(cursor.poll(&db).unwrap().is_empty());

        let gap = db.start_event(&camera, "offline", 4).unwrap();
        assert_eq!(cursor.poll(&db).unwrap()[0].kind, "offline");
        db.conn()
            .execute(
                r#"UPDATE cameras SET config='{"paused":true}' WHERE id=?"#,
                [&camera],
            )
            .unwrap();
        db.end_event(gap, 5).unwrap();
        assert!(cursor.poll(&db).unwrap().is_empty());
        assert!(cursor.gaps.is_empty());
    }

    #[test]
    fn new_subscription_gets_its_first_event_during_another_devices_cooldown() {
        let camera = id();
        let mut devices = vec![Device {
            id: id(),
            owner: "first".into(),
            account: String::new(),
            since: 0,
            settings: settings(&camera),
        }];
        let mut queue = Queue::default();
        let mut event = Notice {
            camera,
            kind: "motion".into(),
            start: 100,
        };
        queue.collect(&devices, vec![event.clone()]);
        queue.complete(&devices[0].id, Delivery::Sent);
        devices.push(Device {
            id: id(),
            since: 101,
            ..devices[0].clone()
        });
        event.start = 102;
        queue.collect(&devices, vec![event]);
        assert_eq!(queue.pending.len(), 1);
        assert!(queue.pending.contains_key(&devices[1].id));
        queue.collect(&[], vec![]);
        assert!(queue.pending.is_empty() && queue.recent.is_empty());
    }

    #[test]
    fn queue_groups_repeats_filters_cameras_and_summarizes_delays() {
        let camera = id();
        let devices = [Device {
            id: id(),
            owner: "example".into(),
            account: String::new(),
            since: 0,
            settings: settings(&camera),
        }];
        let key = &devices[0].id;
        let mut queue = Queue::default();
        queue.collect(
            &devices,
            vec![
                Notice {
                    camera: id(),
                    kind: "motion".into(),
                    start: 1,
                },
                Notice {
                    camera: camera.clone(),
                    kind: "storage".into(),
                    start: 1,
                },
            ],
        );
        assert!(queue.pending.is_empty());
        let notice = Notice {
            camera: camera.clone(),
            kind: "motion".into(),
            start: 100,
        };
        queue.collect(&devices, vec![notice; 1000]);
        assert_eq!(queue.pending.len(), 1);
        let latest = json!({"camera":camera,"kind":"motion","start":100,"name":"Counter"});
        assert_eq!(
            queue.pending[key].message(100, "UTC", "Counter"),
            (
                json!({"camera":camera,"kind":"motion","start":100,"name":"Counter","zone":"UTC"}),
                30
            )
        );
        assert_eq!(
            queue.pending[key].message(30100, "UTC", "Counter").0,
            json!({"kind":"summary","count":1,"zone":"UTC","latest":latest})
        );
        queue.complete(key, Delivery::Retry(Code::SERVICE_UNAVAILABLE));
        assert!(queue.pending[key].due > Instant::now());
        queue.collect(
            &devices,
            vec![Notice {
                camera: camera.clone(),
                kind: "offline".into(),
                start: 101,
            }],
        );
        assert_eq!(
            queue.pending[key].message(102, "UTC", "Counter").0,
            json!({"kind":"summary","count":2,"zone":"UTC","latest":{
                "camera":camera,"kind":"offline","start":101,"name":"Counter"
            }})
        );
        queue.complete(key, Delivery::Sent);
        assert!(queue.pending.is_empty());
    }

    #[test]
    fn retry_uses_latest_allowed_event_current_camera_name_and_device_zone() {
        let (_dir, db) = store();
        let a = id();
        let b = id();
        let cameras = vec![a.clone(), b.clone()];
        db.conn()
            .execute(
                "INSERT INTO users VALUES('reader','synthetic',0,?)",
                [json!(cameras).to_string()],
            )
            .unwrap();
        db.conn()
            .execute(
                "INSERT INTO cameras(id,config,secret,priority,days) VALUES(?,?,'unused',0,0)",
                [&a, &json!({"name":"Counter","extra":"private"}).to_string()],
            )
            .unwrap();
        let inner = Inner::load(db.clone()).unwrap();
        let mut device = Device {
            id: id(),
            owner: "reader".into(),
            account: account(&db, "reader", &cameras).unwrap(),
            since: 0,
            settings: Settings {
                zone: "America/New_York".into(),
                cameras,
                ..settings(&a)
            },
        };
        inner.devices.lock().unwrap().push(device.clone());
        assert_eq!(
            inner.prepare(&device, None, 200).unwrap(),
            Some((json!({"kind":"test"}), 30))
        );
        let mut queue = Queue::default();
        let alert = |camera: &str, start| Notice {
            camera: camera.into(),
            kind: "motion".into(),
            start,
        };
        let devices = std::slice::from_ref(&device);
        queue.collect(devices, vec![alert(&a, 200)]);
        let next = |queue: &Queue| {
            inner
                .prepare(&device, queue.pending.get(&device.id), 2200)
                .unwrap()
        };
        assert_eq!(
            next(&queue),
            Some((
                json!({"camera":a,"kind":"motion","start":200,"name":"Counter","zone":"America/New_York"}),
                28
            ))
        );
        queue.complete(&device.id, Delivery::Retry(Code::SERVICE_UNAVAILABLE));
        db.conn()
            .execute(
                "UPDATE cameras SET config=?",
                [json!({"name":"Lobby"}).to_string()],
            )
            .unwrap();
        queue.collect(devices, vec![alert(&b, 100), alert(&id(), 300)]);
        assert_eq!(
            next(&queue),
            Some((
                json!({"kind":"summary","count":2,"zone":"America/New_York","latest":{
                    "camera":a,"kind":"motion","start":200,"name":"Lobby"
                }}),
                30
            ))
        );
        db.conn()
            .execute("UPDATE users SET cameras='[]'", [])
            .unwrap();
        assert_eq!(next(&queue), None);
        device.since = 1;
        queue.collect(&[device], vec![]);
        assert!(queue.pending.is_empty());
    }

    #[tokio::test]
    async fn encrypted_registration_is_bound_to_the_viewer() {
        let (_dir, db) = store();
        let camera = id();
        db.conn()
            .execute(
                "INSERT INTO users VALUES('reader','synthetic',0,?)",
                [json!([camera]).to_string()],
            )
            .unwrap();
        // Intentionally construct only the registry. No delivery task starts.
        let push = Push(Arc::new(Inner::load(db.clone()).unwrap()));
        let mut payload = serde_json::to_value(settings(&camera)).unwrap();
        payload["action"] = json!("subscribe");
        payload["subscription"]["expirationTime"] = Value::Null;
        let subscribe = || serde_json::from_value(payload.clone()).unwrap();
        assert_eq!(
            push.update("unknown", subscribe()).await,
            Err(Code::FORBIDDEN)
        );
        let registered = push.update("reader", subscribe()).await.unwrap();
        assert_eq!(
            registered,
            push.update("reader", subscribe()).await.unwrap()
        );
        let tracked = registered["id"].as_str().unwrap();
        let info = push.info("reader", Some(tracked)).await.unwrap();
        assert_eq!(info["registered"], true);
        assert_eq!(info["total"], 1);
        assert_eq!(info["apple"], 0);
        assert_eq!(
            push.info("reader", None).await.unwrap()["registered"],
            Value::Null
        );
        let raw = fs::read(db.root.join(REGISTRY)).unwrap();
        assert!(!String::from_utf8_lossy(&raw).contains("fcm.googleapis.com"));
        let reloaded = Push(Arc::new(Inner::load(db.clone()).unwrap()));
        assert_eq!(
            push.info("reader", None).await,
            reloaded.info("reader", None).await
        );
        let key = registered["id"].as_str().unwrap();
        let unsubscribe = || Command::Unsubscribe { id: key.into() };
        assert_eq!(
            reloaded.update("other", unsubscribe()).await,
            Err(Code::NOT_FOUND)
        );
        db.conn()
            .execute("UPDATE users SET hash='replacement'", [])
            .unwrap();
        let summary = reloaded.info("reader", Some(tracked)).await.unwrap();
        assert_eq!(summary["total"], 0);
        assert_eq!(summary["registered"], false);
        db.conn()
            .execute("UPDATE users SET cameras='[]'", [])
            .unwrap();
        assert_eq!(
            reloaded.update("reader", subscribe()).await,
            Err(Code::FORBIDDEN)
        );
        assert!(reloaded.update("reader", unsubscribe()).await.is_ok());
        assert!(Inner::load(db).unwrap().devices.lock().unwrap().is_empty());
    }
}
