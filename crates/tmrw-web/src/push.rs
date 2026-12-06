//! Web Push (decision « Charge cognitive », 2026-12-06): the VAPID keys of the daemon (RFC 8292),
//! made once and kept in `vapid.key` (0600) beside the devices, and the notices sent encrypted
//! (RFC 8291, `aes128gcm`) to the subscription of each paired device. A push service that says
//! the subscription is gone (404, 410) loses it.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde::Serialize;
use web_push_native::WebPushBuilder;
use web_push_native::jwt_simple::algorithms::{ECDSAP256PublicKeyLike as _, ES256KeyPair};

use axum::http;

use tmrw_web_types::{Change, DecisionKind, Detail, SessionState, Snapshot};
use tokio::sync::broadcast;

use crate::backend::{Backend, Follow};
use crate::devices::Devices;

/// The `sub` of the VAPID claims: who runs the server, for the push service.
const CONTACT: &str = "mailto:tmrw@localhost";
/// The longest title a notice carries.
const TITLE_MAX: usize = 80;

/// What a notice is about, which sets its urgency and how long the push service keeps it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PushKind {
    Question,
    Permission,
    /// A pushed state of the work (fait, en cours, suivant).
    Progress,
    Failure,
    /// The end of a batch.
    Batch,
    /// The test of the System page.
    Test,
}

impl PushKind {
    /// `Urgency` (RFC 8030 § 5.3): what waits for the person wakes the phone.
    fn urgency(self) -> &'static str {
        match self {
            Self::Question | Self::Permission => "high",
            Self::Failure | Self::Test => "normal",
            Self::Progress | Self::Batch => "low",
        }
    }

    /// `TTL`: a question still matters in a day, a state is stale within the hour.
    fn ttl(self) -> Duration {
        match self {
            Self::Question | Self::Permission => Duration::from_secs(24 * 3600),
            Self::Failure => Duration::from_secs(12 * 3600),
            Self::Progress | Self::Batch => Duration::from_secs(3600),
            Self::Test => Duration::from_secs(300),
        }
    }
}

/// What one notification says: a short title and where it leads, never code nor secret.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct PushNotice {
    pub kind: PushKind,
    pub title: String,
    /// The session it is about, which a click opens.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
    /// The decision the actions of the notification answer.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub decision: Option<String>,
    /// Whether the question has a recommended option, which an action picks.
    pub recommended: bool,
}

impl PushNotice {
    pub fn new(kind: PushKind, title: &str) -> Self {
        let title = title.lines().next().unwrap_or_default().trim();
        let title = match title.char_indices().nth(TITLE_MAX) {
            Some((cut, _)) => format!("{}…", &title[..cut]),
            None => title.to_owned(),
        };
        Self {
            kind,
            title,
            session: None,
            decision: None,
            recommended: false,
        }
    }

    pub fn in_session(mut self, session: &str) -> Self {
        self.session = Some(session.to_owned());
        self
    }

    pub fn answering(mut self, decision: &str, recommended: bool) -> Self {
        self.decision = Some(decision.to_owned());
        self.recommended = recommended;
        self
    }
}

/// What of the Vue becomes a notice: a new question or permission, a session that fails, a
/// session that ends. The title is the name of the project only: the notification shows the kind
/// in the language of the device, and never the text of a command, of a file or of a question.
#[derive(Default)]
pub(crate) struct Watch {
    decisions: HashSet<String>,
    /// The state of each session and the elements its pushed state counts as finished.
    sessions: HashMap<String, (SessionState, u32)>,
}

impl Watch {
    /// Knows what `snapshot` holds already: it was there before the server, nothing to tell.
    pub(crate) fn new(snapshot: &Snapshot) -> Self {
        Self {
            decisions: snapshot.decisions.iter().map(|d| d.id.clone()).collect(),
            sessions: snapshot
                .sessions
                .iter()
                .map(|session| (session.id.clone(), (session.state, finished(session))))
                .collect(),
        }
    }

    pub(crate) fn notice(&mut self, change: &Change) -> Option<PushNotice> {
        match change {
            Change::DecisionUpsert { value } => {
                let kind = match value.kind {
                    DecisionKind::Question => PushKind::Question,
                    DecisionKind::Permission => PushKind::Permission,
                    _ => return None,
                };
                if !self.decisions.insert(value.id.clone()) {
                    return None;
                }
                let recommended = matches!(
                    &value.detail,
                    Detail::Question { question } if !question.options.is_empty()
                );
                let notice = PushNotice::new(kind, project_name(value.project.as_deref()))
                    .answering(&value.id, recommended);
                Some(match value.id.split_once('/') {
                    Some((session, _)) if session != "inbox" => notice.in_session(session),
                    _ => notice,
                })
            }
            Change::DecisionRemove { id } => {
                self.decisions.remove(id);
                None
            }
            Change::SessionUpsert { value } => {
                let now = (value.state, finished(value));
                let before = self.sessions.insert(value.id.clone(), now);
                let project = project_name(Some(&value.project));
                let kind = match (before.map(|(state, _)| state), value.state) {
                    (before, SessionState::Failed) if before != Some(SessionState::Failed) => {
                        PushKind::Failure
                    }
                    (Some(before), SessionState::Done) if before != SessionState::Done => {
                        PushKind::Batch
                    }
                    (Some(_), SessionState::Working | SessionState::Waiting)
                        if before.is_some_and(|(_, done)| now.1 > done) =>
                    {
                        let title = value.progress.as_ref().map_or_else(
                            || project.to_owned(),
                            |line| format!("{project} · {}/{}", line.finished, line.total),
                        );
                        return Some(
                            PushNotice::new(PushKind::Progress, &title).in_session(&value.id),
                        );
                    }
                    _ => return None,
                };
                Some(PushNotice::new(kind, project).in_session(&value.id))
            }
            Change::SessionRemove { id } => {
                self.sessions.remove(id);
                None
            }
            _ => None,
        }
    }
}

/// The elements the pushed state of `session` counts as finished.
fn finished(session: &tmrw_web_types::Session) -> u32 {
    session.progress.as_ref().map_or(0, |line| line.finished)
}

/// The last component of a project's path.
fn project_name(project: Option<&str>) -> &str {
    project
        .map(|path| path.trim_end_matches('/'))
        .and_then(|path| path.rsplit('/').next())
        .filter(|name| !name.is_empty())
        .unwrap_or("tmrw")
}

/// Follows the Vue of `backend` and pushes what [`Watch`] makes of it, until the feed closes.
pub(crate) async fn follow(backend: Arc<dyn Backend>, push: Arc<Pusher>) {
    let mut watch = Watch::new(&backend.snapshot());
    let Follow::From { mut live, .. } = backend.follow(None) else {
        return;
    };
    loop {
        match live.recv().await {
            Ok(delta) => {
                if let Some(notice) = watch.notice(&delta.change) {
                    let push = Arc::clone(&push);
                    tokio::spawn(async move { push.notify(&notice).await });
                }
            }
            Err(broadcast::error::RecvError::Lagged(_)) => {}
            Err(broadcast::error::RecvError::Closed) => return,
        }
    }
}

/// The VAPID key pair of the server.
pub(crate) struct Vapid(ES256KeyPair);

impl Vapid {
    /// The pair in `dir/vapid.key`, made and kept (0600) the first time.
    pub(crate) fn load_or_create(dir: &Path) -> io::Result<Self> {
        let path = dir.join("vapid.key");
        if let Some(pair) = fs::read_to_string(&path)
            .ok()
            .and_then(|text| URL_SAFE_NO_PAD.decode(text.trim()).ok())
            .and_then(|bytes| ES256KeyPair::from_bytes(&bytes).ok())
        {
            return Ok(Self(pair));
        }
        let pair = ES256KeyPair::generate();
        fs::create_dir_all(dir)?;
        store_secret(&path, &URL_SAFE_NO_PAD.encode(pair.to_bytes()))?;
        Ok(Self(pair))
    }

    /// The public key, uncompressed and in base64url: the `applicationServerKey` of the browser.
    pub(crate) fn public_key(&self) -> String {
        URL_SAFE_NO_PAD.encode(self.0.public_key().public_key().to_bytes_uncompressed())
    }
}

/// Writes `text` to `path`, readable by the user only.
fn store_secret(path: &Path, text: &str) -> io::Result<()> {
    use std::io::Write as _;
    use std::os::unix::fs::OpenOptionsExt as _;
    let temp = path.with_extension("tmp");
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&temp)?;
    file.write_all(text.as_bytes())?;
    fs::rename(temp, path)
}

/// Sends the notices to the subscribed devices.
pub struct Pusher {
    vapid: Vapid,
    devices: Arc<Devices>,
    client: reqwest::Client,
}

impl Pusher {
    pub(crate) fn new(devices: Arc<Devices>) -> io::Result<Self> {
        Ok(Self {
            vapid: Vapid::load_or_create(devices.dir())?,
            devices,
            client: reqwest::Client::new(),
        })
    }

    pub(crate) fn public_key(&self) -> String {
        self.vapid.public_key()
    }

    /// Sends `notice` to every subscribed device, unless `notifications.push.<kind>` of the user
    /// file (read each time) turns its kind off; returns how many took it.
    pub async fn notify(&self, notice: &PushNotice) -> usize {
        if !allowed(notice.kind) {
            return 0;
        }
        let mut sent = 0;
        for (device, subscription) in self.devices.subscriptions() {
            if self.send(&device, &subscription, notice).await {
                sent += 1;
            }
        }
        sent
    }

    /// Sends `notice` to `device` only, if it is subscribed.
    pub(crate) async fn notify_device(&self, device: &str, notice: &PushNotice) -> bool {
        match self
            .devices
            .subscriptions()
            .into_iter()
            .find(|(name, _)| name == device)
        {
            Some((device, subscription)) => self.send(&device, &subscription, notice).await,
            None => false,
        }
    }

    async fn send(
        &self,
        device: &str,
        subscription: &serde_json::Value,
        notice: &PushNotice,
    ) -> bool {
        let Ok(body) = serde_json::to_vec(notice) else {
            return false;
        };
        let Some(request) = encrypt(&self.vapid, subscription, notice.kind, body) else {
            tracing::warn!(device, "push: unusable subscription");
            self.devices.unsubscribe(device);
            return false;
        };
        let Ok(request) = reqwest::Request::try_from(request) else {
            return false;
        };
        match self.client.execute(request).await {
            Ok(response) if response.status().is_success() => true,
            Ok(response) if matches!(response.status().as_u16(), 404 | 410) => {
                self.devices.unsubscribe(device);
                false
            }
            Ok(response) => {
                tracing::warn!(device, status = %response.status(), "push refused");
                false
            }
            Err(error) => {
                tracing::warn!(device, error = %error.without_url(), "push failed");
                false
            }
        }
    }
}

/// Whether the user file lets `kind` out; an unreadable file stops nothing.
fn allowed(kind: PushKind) -> bool {
    let Ok(dirs) = tmrw_config::Dirs::from_env() else {
        return true;
    };
    let cwd = std::env::current_dir().unwrap_or_default();
    let name = serde_json::to_value(kind).unwrap_or_default();
    tmrw_config::Config::load(&cwd, dirs.config())
        .push()
        .map_or(true, |settings| {
            settings.allows(name.as_str().unwrap_or_default())
        })
}

/// The request that carries `body` to `subscription`: encrypted, signed, with its TTL and urgency.
fn encrypt(
    vapid: &Vapid,
    subscription: &serde_json::Value,
    kind: PushKind,
    body: Vec<u8>,
) -> Option<http::Request<Vec<u8>>> {
    let builder: WebPushBuilder = serde_json::from_value(subscription.clone()).ok()?;
    let mut request = builder
        .with_valid_duration(kind.ttl())
        .with_vapid(&vapid.0, CONTACT)
        .build(body)
        .ok()?;
    request
        .headers_mut()
        .insert("urgency", http::HeaderValue::from_static(kind.urgency()));
    Some(request)
}

#[cfg(test)]
mod tests {
    use super::*;
    use web_push_native::p256;
    use web_push_native::p256::elliptic_curve::sec1::ToEncodedPoint as _;

    fn b64(text: &str) -> Vec<u8> {
        URL_SAFE_NO_PAD.decode(text).unwrap()
    }

    /// RFC 8291, appendix A: the user agent's keys decrypt the message of the example.
    #[test]
    fn the_message_of_rfc_8291_decrypts() {
        let ua_private =
            p256::SecretKey::from_slice(&b64("q1dXpw3UpT5VOmu_cf_v6ih07Aems3njxI-JWgLcM94"))
                .unwrap();
        assert_eq!(
            ua_private.public_key().to_encoded_point(false).as_bytes(),
            b64(
                "BCVxsr7N_eNgVRqvHtD0zTZsEc6-VV-JvLexhqUzORcxaOzi6-AYWXvTBHm4bjyPjs7Vd8pZGH6SRpkNtoIAiw4"
            )
        );
        let auth = web_push_native::Auth::clone_from_slice(&b64("BTBZMqHH6r4Tts7J_aSIgg"));
        let body = b64(
            "DGv6ra1nlYgDCS1FRnbzlwAAEABBBP4z9KsN6nGRTbVYI_c7VJSPQTBtkgcy27mlmlMoZIIgDll6e3vCYLocI\
             nmYWAmS6TlzAC8wEqKK6PBru3jl7A_yl95bQpu6cVPTpK4Mqgkf1CXztLVBSt2Ks3oZwbuwXPXLWyouBWLVWGNW\
             QexSgSxsj_Qulcy4a-fN",
        );
        let plain = web_push_native::decrypt(body, &ua_private, &auth).unwrap();
        assert_eq!(plain, b"When I grow up, I want to be a watermelon");
    }

    /// What the server sends to the keys of the RFC: aes128gcm, the TTL and urgency of the kind,
    /// a VAPID authorization, and a body only those keys open.
    #[test]
    fn a_notice_goes_out_encrypted_and_signed() {
        let dir = tempfile::tempdir().unwrap();
        let vapid = Vapid::load_or_create(dir.path()).unwrap();
        let again = Vapid::load_or_create(dir.path()).unwrap();
        assert_eq!(vapid.public_key(), again.public_key());
        assert_eq!(b64(&vapid.public_key()).len(), 65);
        let mode = fs::metadata(dir.path().join("vapid.key"))
            .unwrap()
            .permissions();
        assert_eq!(
            std::os::unix::fs::PermissionsExt::mode(&mode) & 0o777,
            0o600
        );

        let ua_private =
            p256::SecretKey::from_slice(&b64("q1dXpw3UpT5VOmu_cf_v6ih07Aems3njxI-JWgLcM94"))
                .unwrap();
        let subscription = serde_json::json!({
            "endpoint": "https://push.example.net/push/JzLQ3raZJfFBR0aqvOMsLrt54w4rJUsV",
            "keys": {
                "p256dh": "BCVxsr7N_eNgVRqvHtD0zTZsEc6-VV-JvLexhqUzORcxaOzi6-AYWXvTBHm4bjyPjs7Vd8pZGH6SRpkNtoIAiw4",
                "auth": "BTBZMqHH6r4Tts7J_aSIgg",
            },
        });
        let notice = PushNotice::new(PushKind::Permission, "Permission").answering("s/1", false);
        let request = encrypt(
            &vapid,
            &subscription,
            notice.kind,
            serde_json::to_vec(&notice).unwrap(),
        )
        .unwrap();
        let headers = request.headers();
        assert_eq!(headers["content-encoding"], "aes128gcm");
        assert_eq!(headers["urgency"], "high");
        assert_eq!(headers["ttl"], "86400");
        assert!(
            headers["authorization"]
                .to_str()
                .unwrap()
                .starts_with("vapid t=")
        );
        let auth = web_push_native::Auth::clone_from_slice(&b64("BTBZMqHH6r4Tts7J_aSIgg"));
        let plain = web_push_native::decrypt(request.into_body(), &ua_private, &auth).unwrap();
        let sent: serde_json::Value = serde_json::from_slice(&plain).unwrap();
        assert_eq!(sent["kind"], "permission");
        assert_eq!(sent["decision"], "s/1");
    }

    fn decision(id: &str, kind: DecisionKind, detail: Detail) -> Change {
        Change::DecisionUpsert {
            value: tmrw_web_types::Decision {
                id: id.into(),
                kind,
                title: "rm -rf target".into(),
                context: String::new(),
                impact: 0,
                impact_label: String::new(),
                signal: tmrw_web_types::Signal::Warn,
                estimate_secs: 0,
                created_at: 0,
                action: String::new(),
                objective: None,
                project: Some("/home/me/tmrw".into()),
                outside_envelope: false,
                detail,
            },
        }
    }

    #[test]
    fn a_new_question_or_permission_is_told_once_without_its_text() {
        let mut watch = Watch::default();
        let permission = decision(
            "s1/p1",
            DecisionKind::Permission,
            Detail::Permission {
                command: "rm -rf target".into(),
                note: String::new(),
                proposal: None,
            },
        );
        let notice = watch.notice(&permission).unwrap();
        assert_eq!(notice.kind, PushKind::Permission);
        assert_eq!(notice.title, "tmrw");
        assert_eq!(notice.session.as_deref(), Some("s1"));
        assert_eq!(notice.decision.as_deref(), Some("s1/p1"));
        assert!(!serde_json::to_string(&notice).unwrap().contains("rm -rf"));
        assert!(watch.notice(&permission).is_none());
        let question = decision(
            "inbox/7",
            DecisionKind::Question,
            Detail::Question {
                question: tmrw_web_types::Question {
                    text: "Which?".into(),
                    options: vec!["A".into(), "B".into()],
                },
            },
        );
        let notice = watch.notice(&question).unwrap();
        assert!(notice.recommended);
        assert_eq!(notice.session, None);
        let budget = decision(
            "b",
            DecisionKind::Budget,
            Detail::Budget { accounts: vec![] },
        );
        assert!(watch.notice(&budget).is_none());
    }

    #[test]
    fn a_session_tells_its_failure_and_its_end_once() {
        let mut watch = Watch::default();
        let session = |state, finished| Change::SessionUpsert {
            value: tmrw_web_types::Session {
                id: "s1".into(),
                title: "secret prompt".into(),
                project: "/w/app".into(),
                branch: String::new(),
                state,
                status: String::new(),
                account: String::new(),
                started_at: 0,
                ended_at: None,
                objective: None,
                ticket: None,
                segments: vec![],
                host: None,
                progress: Some(tmrw_web_types::ProgressLine {
                    agents: 1,
                    finished,
                    total: 5,
                    eta_min: None,
                    waiting: 0,
                    question: false,
                }),
            },
        };
        assert!(watch.notice(&session(SessionState::Working, 1)).is_none());
        assert!(watch.notice(&session(SessionState::Working, 1)).is_none());
        let progress = watch.notice(&session(SessionState::Working, 2)).unwrap();
        assert_eq!(
            (progress.kind, progress.title.as_str()),
            (PushKind::Progress, "app · 2/5")
        );
        let done = watch.notice(&session(SessionState::Done, 5)).unwrap();
        assert_eq!((done.kind, done.title.as_str()), (PushKind::Batch, "app"));
        assert!(watch.notice(&session(SessionState::Done, 5)).is_none());
        let failed = watch.notice(&session(SessionState::Failed, 5)).unwrap();
        assert_eq!(failed.kind, PushKind::Failure);
        assert!(watch.notice(&session(SessionState::Failed, 5)).is_none());
    }

    #[test]
    fn a_title_keeps_one_short_line() {
        let notice = PushNotice::new(PushKind::Question, &format!("{}\nsecond", "é".repeat(100)));
        assert_eq!(notice.title, format!("{}…", "é".repeat(TITLE_MAX)));
    }
}
