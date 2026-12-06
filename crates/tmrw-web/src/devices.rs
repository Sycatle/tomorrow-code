//! The devices that may talk to the server, and the one-time codes that add them. A code is worth
//! five minutes and one use; it buys a 256-bit token that the browser keeps in a cookie. Only the
//! SHA-256 of codes and tokens is stored (0600), so the files give nothing to whoever reads them.
//! A device lives until it is revoked. Its Web Push subscription (`push.json`, 0600) goes with it.

use std::fs;
use std::future::Future;
use std::io::{self, Write as _};
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tmrw_web_types::{Device, DeviceKind, Pairing, Timestamp};
use tokio::sync::broadcast;

/// How long a pairing code lives, in seconds.
pub const CODE_TTL: Timestamp = 300;
/// The cookie that carries the token of a device.
pub(crate) const COOKIE: &str = "tmrw_device";
/// A device's `seen` is rewritten at most this often, in seconds.
const SEEN_GRAIN: Timestamp = 60;

#[derive(Serialize, Deserialize, Clone)]
struct Record {
    name: String,
    kind: DeviceKind,
    hash: String,
    added: Timestamp,
    seen: Timestamp,
}

/// The Web Push subscription of a device, as its browser gave it (`endpoint`, `keys`).
#[derive(Serialize, Deserialize, Clone)]
struct Subscribed {
    device: String,
    subscription: serde_json::Value,
}

#[derive(Serialize, Deserialize)]
struct Pending {
    hash: String,
    expires: Timestamp,
}

/// Who a request is: the name of its device.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Identity(pub String);

pub struct Devices {
    dir: PathBuf,
    devices: PathBuf,
    codes: PathBuf,
    subscriptions: PathBuf,
    /// Serializes the read-modify-write of the two files within this process.
    lock: Mutex<()>,
    revoked: broadcast::Sender<String>,
}

impl Devices {
    /// The store under `dir` (`~/.local/share/tmrw`): `devices.json`, `pairing.json` and
    /// `push.json`.
    pub fn new(dir: &Path) -> Self {
        Self {
            dir: dir.to_owned(),
            devices: dir.join("devices.json"),
            codes: dir.join("pairing.json"),
            subscriptions: dir.join("push.json"),
            lock: Mutex::new(()),
            revoked: broadcast::channel(16).0,
        }
    }

    /// Whether a device is paired: a remote surface exists.
    pub fn any(&self) -> bool {
        !load::<Record>(&self.devices).is_empty()
    }

    /// A new code, valid for [`CODE_TTL`] seconds and one use. Older codes stay valid until they
    /// expire. `qr_svg` is the QR code of `link_base` + `#` + code.
    pub fn mint(&self, link_base: &str) -> io::Result<Pairing> {
        let now = now();
        let code = random_hex(16);
        let _guard = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        let mut codes: Vec<Pending> = load(&self.codes);
        codes.retain(|pending| pending.expires > now);
        codes.push(Pending {
            hash: hash(&code),
            expires: now + CODE_TTL,
        });
        store(&self.codes, &codes)?;
        Ok(Pairing {
            qr_svg: qr_svg(&format!("{link_base}#{code}")),
            code,
            expires_at: now + CODE_TTL,
        })
    }

    /// Spends `code` for a new device and returns its token, once. `None` for a code that is
    /// unknown, spent or expired.
    pub fn redeem(&self, code: &str, name: &str, kind: DeviceKind) -> Option<String> {
        let now = now();
        let _guard = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        let mut codes: Vec<Pending> = load(&self.codes);
        let wanted = hash(code);
        let found = codes
            .iter()
            .position(|pending| pending.hash == wanted && pending.expires > now)?;
        codes.remove(found);
        codes.retain(|pending| pending.expires > now);
        store(&self.codes, &codes).ok()?;
        self.enroll(name, kind)
    }

    /// A device for a script, without a code: its token, shown once and kept hashed. The caller
    /// names it; it is revoked like any other.
    pub fn issue(&self, name: &str) -> Option<String> {
        let _guard = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        self.enroll(name, DeviceKind::Script)
    }

    /// Adds a device under a free name and returns its token. The caller holds the lock.
    fn enroll(&self, name: &str, kind: DeviceKind) -> Option<String> {
        let now = now();
        let token = random_hex(32);
        let mut devices: Vec<Record> = load(&self.devices);
        let base = if name.trim().is_empty() {
            "Appareil"
        } else {
            name.trim()
        };
        let mut unique = base.to_owned();
        let mut n = 2;
        while devices.iter().any(|device| device.name == unique) {
            unique = format!("{base} {n}");
            n += 1;
        }
        devices.push(Record {
            name: unique,
            kind,
            hash: hash(&token),
            added: now,
            seen: now,
        });
        store(&self.devices, &devices).ok()?;
        Some(token)
    }

    /// The device that holds `token`, if it was not revoked.
    pub(crate) fn identify(&self, token: &str) -> Option<Identity> {
        let now = now();
        let wanted = hash(token);
        let _guard = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        let mut devices: Vec<Record> = load(&self.devices);
        let device = devices.iter_mut().find(|device| device.hash == wanted)?;
        let identity = Identity(device.name.clone());
        if now - device.seen >= SEEN_GRAIN {
            device.seen = now;
            let _ = store(&self.devices, &devices);
        }
        Some(identity)
    }

    /// The names and kinds of the paired devices, for the CLI.
    pub fn names(&self) -> Vec<(String, DeviceKind)> {
        let _guard = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        load::<Record>(&self.devices)
            .into_iter()
            .map(|device| (device.name, device.kind))
            .collect()
    }

    /// Removes `name` from the CLI, where no device is current, and cuts its open streams.
    pub fn revoke_named(&self, name: &str) -> Result<(), String> {
        self.revoke(name, &Identity(String::new()))
    }

    /// Where the store lives, for the keys of the server.
    pub(crate) fn dir(&self) -> &Path {
        &self.dir
    }

    /// Keeps `subscription` as the one Web Push subscription of `device`.
    pub(crate) fn subscribe(
        &self,
        device: &Identity,
        subscription: serde_json::Value,
    ) -> io::Result<()> {
        let _guard = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        let mut subscribed: Vec<Subscribed> = load(&self.subscriptions);
        subscribed.retain(|entry| entry.device != device.0);
        subscribed.push(Subscribed {
            device: device.0.clone(),
            subscription,
        });
        store(&self.subscriptions, &subscribed)
    }

    /// Forgets the subscription of `device`, if it has one.
    pub(crate) fn unsubscribe(&self, device: &str) {
        let _guard = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        self.drop_subscription(device);
    }

    /// The subscriptions, by device name. The caller holds no lock.
    pub(crate) fn subscriptions(&self) -> Vec<(String, serde_json::Value)> {
        let _guard = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        load::<Subscribed>(&self.subscriptions)
            .into_iter()
            .map(|entry| (entry.device, entry.subscription))
            .collect()
    }

    /// The caller holds the lock.
    fn drop_subscription(&self, device: &str) {
        let mut subscribed: Vec<Subscribed> = load(&self.subscriptions);
        let before = subscribed.len();
        subscribed.retain(|entry| entry.device != device);
        if subscribed.len() != before {
            let _ = store(&self.subscriptions, &subscribed);
        }
    }

    pub(crate) fn list(&self, current: &Identity) -> Vec<Device> {
        let _guard = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        let subscribed: Vec<Subscribed> = load(&self.subscriptions);
        load::<Record>(&self.devices)
            .into_iter()
            .map(|device| Device {
                current: device.name == current.0,
                push: subscribed.iter().any(|entry| entry.device == device.name),
                detail: format!("Added {}", day(device.added)),
                name: device.name,
                kind: device.kind,
                seen: device.seen,
            })
            .collect()
    }

    /// Removes `name`, except the device that asks, and cuts its open streams.
    pub(crate) fn revoke(&self, name: &str, current: &Identity) -> Result<(), String> {
        if name == current.0 {
            return Err("the current device cannot revoke itself".to_owned());
        }
        let _guard = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        let mut devices: Vec<Record> = load(&self.devices);
        let before = devices.len();
        devices.retain(|device| device.name != name);
        if devices.len() == before {
            return Err(format!("appareil inconnu : {name}"));
        }
        store(&self.devices, &devices).map_err(|error| error.to_string())?;
        self.drop_subscription(name);
        let _ = self.revoked.send(name.to_owned());
        Ok(())
    }

    /// Resolves when `identity` is revoked: the end of its streams.
    pub(crate) fn revoked(&self, identity: &Identity) -> impl Future<Output = ()> + Send + use<> {
        let mut feed = self.revoked.subscribe();
        let name = identity.0.clone();
        async move {
            loop {
                match feed.recv().await {
                    Ok(revoked) if revoked == name => return,
                    Err(broadcast::error::RecvError::Closed) => return,
                    _ => {}
                }
            }
        }
    }
}

fn now() -> Timestamp {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs() as Timestamp)
}

fn day(at: Timestamp) -> String {
    let days = at.div_euclid(86_400) + 719_468;
    let era = days.div_euclid(146_097);
    let doe = days.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y}-{m:02}-{d:02}")
}

fn random_hex(bytes: usize) -> String {
    let mut buffer = vec![0u8; bytes];
    getrandom::fill(&mut buffer).expect("the system provides randomness");
    buffer.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn hash(secret: &str) -> String {
    Sha256::digest(secret.as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn load<T: for<'de> Deserialize<'de>>(path: &Path) -> Vec<T> {
    fs::read(path)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

fn store<T: Serialize + ?Sized>(path: &Path, items: &T) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let temp = path.with_extension("tmp");
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&temp)?;
    file.write_all(&serde_json::to_vec_pretty(items).map_err(io::Error::other)?)?;
    fs::rename(temp, path)
}

/// The QR code of `text` as an SVG.
pub fn qr_svg(text: &str) -> String {
    qrcode::QrCode::new(text.as_bytes()).map_or_else(
        |_| String::new(),
        |code| {
            code.render::<qrcode::render::svg::Color<'_>>()
                .min_dimensions(200, 200)
                .build()
        },
    )
}

/// The QR code of `text` in half-block characters, for the terminal.
pub fn qr_text(text: &str) -> String {
    qrcode::QrCode::new(text.as_bytes()).map_or_else(
        |_| String::new(),
        |code| {
            code.render::<qrcode::render::unicode::Dense1x2>()
                .quiet_zone(true)
                .build()
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store_in(dir: &tempfile::TempDir) -> Devices {
        Devices::new(dir.path())
    }

    #[test]
    fn a_code_is_spent_once() {
        let dir = tempfile::tempdir().unwrap();
        let devices = store_in(&dir);
        let code = devices.mint("http://localhost/pair").unwrap().code;
        let token = devices.redeem(&code, "Laptop", DeviceKind::Laptop).unwrap();
        assert!(devices.redeem(&code, "Again", DeviceKind::Laptop).is_none());
        assert_eq!(devices.identify(&token), Some(Identity("Laptop".into())));
    }

    #[test]
    fn an_expired_code_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let devices = store_in(&dir);
        let code = "ab".repeat(16);
        store(
            &devices.codes,
            &[Pending {
                hash: hash(&code),
                expires: now() - 1,
            }],
        )
        .unwrap();
        assert!(devices.redeem(&code, "Late", DeviceKind::Phone).is_none());
    }

    #[test]
    fn revoking_ends_the_token_but_not_the_current_device() {
        let dir = tempfile::tempdir().unwrap();
        let devices = store_in(&dir);
        let mut tokens = Vec::new();
        for name in ["A", "B"] {
            let code = devices.mint("http://localhost/pair").unwrap().code;
            tokens.push(devices.redeem(&code, name, DeviceKind::Laptop).unwrap());
        }
        let a = Identity("A".into());
        assert!(devices.revoke("A", &a).is_err());
        devices.revoke("B", &a).unwrap();
        assert!(devices.identify(&tokens[1]).is_none());
        assert!(devices.identify(&tokens[0]).is_some());
    }

    #[test]
    fn a_subscription_is_kept_per_device_and_goes_with_its_revocation() {
        let dir = tempfile::tempdir().unwrap();
        let devices = store_in(&dir);
        for name in ["A", "B"] {
            let code = devices.mint("http://localhost/pair").unwrap().code;
            devices.redeem(&code, name, DeviceKind::Phone).unwrap();
        }
        let (a, b) = (Identity("A".into()), Identity("B".into()));
        devices
            .subscribe(&b, serde_json::json!({"endpoint": "https://old"}))
            .unwrap();
        devices
            .subscribe(&b, serde_json::json!({"endpoint": "https://new"}))
            .unwrap();
        devices
            .subscribe(&a, serde_json::json!({"endpoint": "https://a"}))
            .unwrap();
        let subscribed = devices.subscriptions();
        assert_eq!(subscribed.len(), 2);
        assert!(subscribed.contains(&("B".into(), serde_json::json!({"endpoint": "https://new"}))));
        assert!(devices.list(&a).iter().all(|device| device.push));
        let mode = fs::metadata(dir.path().join("push.json"))
            .unwrap()
            .permissions();
        assert_eq!(
            std::os::unix::fs::PermissionsExt::mode(&mode) & 0o777,
            0o600
        );
        devices.revoke("B", &a).unwrap();
        assert_eq!(
            devices.subscriptions(),
            vec![("A".into(), serde_json::json!({"endpoint": "https://a"}))]
        );
        devices.unsubscribe("A");
        assert!(devices.subscriptions().is_empty());
    }
}
