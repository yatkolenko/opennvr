//! All routes are relative to the application. DSM terminates TLS and strips the prefix.
use crate::{
    recorder::{Feed, Service},
    store::{Camera, Endpoint, Store, id, now, private_file, sessions, valid_id},
    stream,
};
use argon2::{Argon2, PasswordHash, PasswordHasher, PasswordVerifier, password_hash::SaltString};
use axum::{
    Json, Router,
    body::Body,
    extract::{DefaultBodyLimit, Path, Query, Request, State},
    http::{HeaderMap, HeaderValue, StatusCode as Code, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use rand::rngs::OsRng;
use rusqlite::{OptionalExtension, params};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, VecDeque},
    io::Read,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::sync::Semaphore;

type App = Arc<Server>;
type Api<T = Json<Value>> = Result<T, Code>;
fn internal<T>(_: T) -> Code {
    Code::INTERNAL_SERVER_ERROR
}
fn ok() -> Api {
    Ok(Json(json!({})))
}
fn require(valid: bool) -> Api<()> {
    if valid {
        Ok(())
    } else {
        Err(Code::BAD_REQUEST)
    }
}
fn name_ok(name: &str) -> bool {
    (1..=64).contains(&name.chars().count())
        && name.trim() == name
        && !name.chars().any(char::is_control)
}
fn password_ok(password: &str) -> bool {
    (12..=128).contains(&password.chars().count())
}

const SESSION_TTL: Duration = Duration::from_secs(12 * 3600);
const REMEMBER_TTL: Duration = Duration::from_secs(30 * 24 * 3600);
type Sessions = HashMap<sessions::Key, Session>;

#[derive(Clone)]
struct Session {
    name: String,
    admin: bool,
    cameras: Vec<String>,
    csrf: String,
    expires: Instant,
    ticket: Option<Arc<sessions::Ticket>>,
}
impl Session {
    fn active(&self) -> bool {
        self.expires > Instant::now() && self.ticket.as_ref().is_none_or(|t| t.until > now())
    }
    fn view(&self) -> Value {
        json!({"user":{"name":self.name,"admin":self.admin},"csrf":self.csrf,"setup":false})
    }
    fn sees(&self, cam: &str) -> bool {
        self.admin || self.cameras.iter().any(|id| id == cam)
    }
    fn allow(&self, cam: &str) -> Api<()> {
        if self.sees(cam) {
            Ok(())
        } else {
            Err(Code::NOT_FOUND)
        }
    }
}
struct Server {
    push: Option<crate::push::Push>,
    svc: Arc<Service>,
    sessions: Mutex<Sessions>,
    // Opaque tokens for open edit forms always expire on restart.
    revisions: Mutex<HashMap<String, String>>,
    attempts: Mutex<VecDeque<Instant>>,
    hashing: Arc<Semaphore>,
    storage: Arc<Semaphore>,
    preview: Arc<Semaphore>,
    edit: Arc<tokio::sync::Mutex<()>>,
    cookie: String,
}
fn cookie(headers: &HeaderMap) -> Option<sessions::Key> {
    let token = headers
        .get(header::COOKIE)?
        .to_str()
        .ok()?
        .split(';')
        .find_map(|s| s.trim().strip_prefix("opennvr_sid="))?;
    Some(Sha256::digest(token).into())
}
fn restore_sessions(store: &Store) -> anyhow::Result<Sessions> {
    let tickets = store.tickets()?;
    let mut sessions = Sessions::new();
    let db = store.conn();
    let mut query = db.prepare("SELECT hash,admin,cameras FROM users WHERE name=?")?;
    for ticket in tickets {
        // Never start a fresh 30-day window on reboot or after a clock rollback.
        let remaining = ticket.until.saturating_sub(now());
        if !(1..=REMEMBER_TTL.as_millis() as i64).contains(&remaining) {
            continue;
        }
        let row: Option<(String, bool, String)> = query
            .query_row([&ticket.name], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .optional()?;
        let Some((hash, admin, list)) = row else {
            continue;
        };
        if sessions::account(&hash, admin, &list) != ticket.account {
            continue;
        }
        sessions.insert(
            ticket.key,
            Session {
                name: ticket.name.clone(),
                admin,
                cameras: serde_json::from_str(&list)?,
                csrf: ticket.csrf.clone(),
                expires: Instant::now() + Duration::from_millis(remaining as u64),
                ticket: Some(Arc::new(ticket)),
            },
        );
    }
    Ok(sessions)
}
impl Server {
    // The edit guard serializes all mutations. Keep the hot authentication
    // lock out of fsync, including when a login or logout is cancelled.
    fn update_tickets(
        &self,
        add: Option<&sessions::Ticket>,
        revoke: impl Fn(&sessions::Ticket) -> bool,
    ) -> Api<()> {
        let current: Vec<_> = self
            .sessions
            .lock()
            .unwrap()
            .values()
            .filter_map(|s| s.ticket.clone())
            .collect();
        let mut next: Vec<_> = current
            .iter()
            .map(Arc::as_ref)
            .filter(|t| !revoke(t) && t.until > now())
            .collect();
        if let Some(ticket) = add {
            if next.len() >= sessions::MAX_TICKETS {
                return Err(Code::TOO_MANY_REQUESTS);
            }
            next.push(ticket);
        } else if next.len() == current.len() {
            return Ok(());
        }
        self.svc
            .store
            .save_tickets(&next)
            .map_err(|_| Code::SERVICE_UNAVAILABLE)
    }
    fn auth(&self, h: &HeaderMap) -> Api<Session> {
        let sessions = self.sessions.lock().unwrap();
        sessions
            .get(&cookie(h).ok_or(Code::UNAUTHORIZED)?)
            .filter(|s| s.active())
            .cloned()
            .ok_or(Code::UNAUTHORIZED)
    }
    fn require_admin(&self, h: &HeaderMap) -> Api<()> {
        if self.auth(h)?.admin {
            Ok(())
        } else {
            Err(Code::FORBIDDEN)
        }
    }
    fn edit(&self, h: &HeaderMap, admin: bool) -> Api<Session> {
        let s = self.auth(h)?;
        if admin && !s.admin || h.get("X-CSRF").and_then(|v| v.to_str().ok()) != Some(&s.csrf) {
            return Err(Code::FORBIDDEN);
        }
        Ok(s)
    }
    fn setup(&self) -> Api<bool> {
        self.svc
            .store
            .conn()
            .query_row("SELECT NOT EXISTS(SELECT 1 FROM users)", [], |r| r.get(0))
            .map_err(internal)
    }
    // Account mutations hold the edit guard. Check identity and original role
    // before hashing passwords, without holding the SQLite connection.
    fn user_role(&self, name: &str, revision: Option<&str>) -> Api<Option<bool>> {
        let role = self
            .svc
            .store
            .conn()
            .query_row("SELECT admin FROM users WHERE name=?", [name], |r| r.get(0))
            .optional()
            .map_err(internal)?;
        if let Some(expected) = revision {
            let tokens = self.revisions.lock().unwrap();
            if role.is_none() || tokens.get(name).map(String::as_str) != Some(expected) {
                return Err(Code::PRECONDITION_FAILED);
            }
        }
        Ok(role)
    }
    fn confirm_admin(&self, actor: &Session, password: Option<String>) -> Api<()> {
        let password = password.ok_or(Code::FORBIDDEN)?;
        let digest = self
            .svc
            .store
            .conn()
            .query_row(
                "SELECT hash FROM users WHERE name=? AND admin=1",
                [&actor.name],
                |r| r.get(0),
            )
            .optional()
            .map_err(internal)?
            .ok_or(Code::FORBIDDEN)?;
        verify(password, digest)
    }
    fn revoke_devices(&self, name: &str, dropping_admin: bool) -> Api<()> {
        // Check before touching subscriptions. The write below independently
        // enforces this invariant even if the table changes in the meantime.
        if dropping_admin
            && !self
                .svc
                .store
                .conn()
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM users WHERE admin=1 AND name<>?)",
                    [name],
                    |r| r.get::<_, bool>(0),
                )
                .map_err(internal)?
        {
            return Err(Code::CONFLICT);
        }
        if let Some(push) = &self.push {
            push.revoke(name).map_err(|_| Code::SERVICE_UNAVAILABLE)?;
        }
        self.update_tickets(None, |t| t.name == name)
    }
    // Call while still holding the connection, after commit. A concurrent
    // /users read can never pair a new row with an old form token.
    fn invalidate(&self, name: &str, keep_sid: Option<sessions::Key>) {
        self.revisions.lock().unwrap().remove(name);
        self.sessions.lock().unwrap().retain(|sid, s| {
            if s.name != name {
                return true;
            }
            if Some(*sid) != keep_sid {
                return false;
            }
            // A self-service password change keeps only the current
            // sign-in, never the ticket bound to the old password.
            s.ticket = None;
            s.expires = s.expires.min(Instant::now() + SESSION_TTL);
            true
        });
    }
    fn limit(&self) -> Api<()> {
        let mut queue = self.attempts.lock().unwrap();
        queue.retain(|instant| instant.elapsed().as_secs() < 60);
        if queue.len() >= 15 {
            return Err(Code::TOO_MANY_REQUESTS);
        }
        queue.push_back(Instant::now());
        Ok(())
    }
    fn feed(&self, h: &HeaderMap, cam: &str) -> Api<Feed> {
        self.auth(h)?.allow(cam)?;
        self.svc
            .feeds
            .lock()
            .unwrap()
            .get(cam)
            .cloned()
            .ok_or(Code::NOT_FOUND)
    }
}
// A stalled volume must never occupy a Tokio network worker. Bound queued
// disk work even when clients disconnect and retry before fsync completes.
const STORAGE_JOBS: usize = 8;
async fn storage<T: Send + 'static>(
    a: &App,
    job: impl FnOnce(&App) -> Api<T> + Send + 'static,
) -> Api<T> {
    let permit = a
        .storage
        .clone()
        .try_acquire_owned()
        .map_err(|_| Code::SERVICE_UNAVAILABLE)?;
    let app = a.clone();
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        job(&app)
    })
    .await
    .map_err(internal)?
}

// Serialize credential checks, issuance and changes through their final
// side effects even if the request future is cancelled during a disk wait.
async fn account<T: Send + 'static>(
    a: &App,
    authentication: bool,
    job: impl FnOnce(&App) -> Api<T> + Send + 'static,
) -> Api<T> {
    let permit = if authentication {
        a.limit()?;
        Some(
            a.hashing
                .clone()
                .try_acquire_owned()
                .map_err(|_| Code::TOO_MANY_REQUESTS)?,
        )
    } else {
        None
    };
    let lock = a.edit.clone().lock_owned().await;
    storage(a, move |a| {
        let _lock = lock;
        let _permit = permit;
        job(a)
    })
    .await
}

async fn session(State(a): State<App>, h: HeaderMap) -> Api {
    Ok(Json(match a.auth(&h) {
        Ok(s) => s.view(),
        Err(_) => json!({"user":null,"setup":storage(&a, |a| a.setup()).await?,"csrf":""}),
    }))
}
fn hash(password: String) -> Api<String> {
    Argon2::default()
        .hash_password(password.as_bytes(), &SaltString::generate(&mut OsRng))
        .map(|h| h.to_string())
        .map_err(internal)
}

fn verify(password: String, digest: String) -> Api<()> {
    let hash = PasswordHash::new(&digest).map_err(|_| Code::FORBIDDEN)?;
    Argon2::default()
        .verify_password(password.as_bytes(), &hash)
        .map_err(|_| Code::FORBIDDEN)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Login {
    name: String,
    password: String,
    token: Option<String>,
    #[serde(default)]
    remember: bool,
}
async fn setup(State(a): State<App>, Json(data): Json<Login>) -> Api<Response> {
    account(&a, true, move |a| {
        require(name_ok(&data.name) && password_ok(&data.password))?;
        if !a.setup()? {
            return Err(Code::CONFLICT);
        }
        let path = a.svc.store.root.join("setup.token");
        let mut token = String::new();
        private_file(&path)
            .map_err(internal)?
            .take(100)
            .read_to_string(&mut token)
            .map_err(internal)?;
        if !valid_id(token.trim()) || data.token.as_deref() != Some(token.trim()) {
            return Err(Code::FORBIDDEN);
        }
        let digest = hash(data.password)?;
        a.svc
            .store
            .conn()
            .execute(
                "INSERT INTO users VALUES(?,?,1,'[]')",
                params![data.name, digest],
            )
            .map_err(internal)?;
        let _ = std::fs::remove_file(path);
        issue(a, data.name, true, vec![], None)
    })
    .await
}
async fn login(State(a): State<App>, Json(data): Json<Login>) -> Api<Response> {
    account(&a, true, move |a| {
        let user = a
            .svc
            .store
            .conn()
            .query_row(
                "SELECT hash,admin,cameras FROM users WHERE name=?",
                [&data.name],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, bool>(1)?,
                        r.get::<_, String>(2)?,
                    ))
                },
            )
            .optional()
            .map_err(internal)?;
        let Some((digest, admin, list)) = user else {
            let _ = hash(data.password);
            return Err(Code::FORBIDDEN);
        };
        let account = data
            .remember
            .then(|| sessions::account(&digest, admin, &list));
        verify(data.password, digest)?;
        issue(
            a,
            data.name,
            admin,
            serde_json::from_str(&list).map_err(internal)?,
            account,
        )
    })
    .await
}
fn issue(
    a: &App,
    name: String,
    admin: bool,
    cameras: Vec<String>,
    account: Option<sessions::Key>,
) -> Api<Response> {
    {
        let mut sessions = a.sessions.lock().unwrap();
        sessions.retain(|_, s| s.active());
        if sessions.len() >= 128 {
            return Err(Code::TOO_MANY_REQUESTS);
        }
    }
    let sid = id();
    let key = Sha256::digest(&sid).into();
    let csrf = id();
    let ttl = if account.is_some() {
        REMEMBER_TTL
    } else {
        SESSION_TTL
    };
    let ticket = account.map(|account| {
        Arc::new(sessions::Ticket {
            key,
            name: name.clone(),
            csrf: csrf.clone(),
            account,
            until: now() + ttl.as_millis() as i64,
        })
    });
    if let Some(t) = ticket.as_deref() {
        a.update_tickets(Some(t), |_| false)?;
    }
    let s = Session {
        name,
        admin,
        cameras,
        csrf,
        expires: Instant::now() + ttl,
        ticket,
    };
    let response = (
        [(
            header::SET_COOKIE,
            format!("opennvr_sid={sid}; Max-Age={}; {}", ttl.as_secs(), a.cookie),
        )],
        Json(s.view()),
    )
        .into_response();
    a.sessions.lock().unwrap().insert(key, s);
    Ok(response)
}
async fn logout(State(a): State<App>, h: HeaderMap) -> Api<Response> {
    a.edit(&h, false)?;
    account(&a, false, move |a| {
        let session = a.edit(&h, false)?;
        let key = cookie(&h).ok_or(Code::UNAUTHORIZED)?;
        if session.ticket.is_some() {
            a.update_tickets(None, |t| t.key == key)?;
        }
        a.sessions.lock().unwrap().remove(&key);
        Ok(())
    })
    .await?;
    Ok((
        [(
            header::SET_COOKIE,
            format!("opennvr_sid=; Max-Age=0; {}", a.cookie),
        )],
        ok()?,
    )
        .into_response())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ChangePassword {
    current_password: String,
    new_password: String,
}

async fn change_password(
    State(a): State<App>,
    h: HeaderMap,
    Json(data): Json<ChangePassword>,
) -> Api {
    a.edit(&h, false)?;
    require(password_ok(&data.new_password))?;
    account(&a, true, move |a| {
        let session = a.edit(&h, false)?;
        let sid = cookie(&h).ok_or(Code::UNAUTHORIZED)?;
        let digest: String = a
            .svc
            .store
            .conn()
            .query_row(
                "SELECT hash FROM users WHERE name=?",
                [&session.name],
                |r| r.get(0),
            )
            .optional()
            .map_err(internal)?
            .ok_or(Code::UNAUTHORIZED)?;
        verify(data.current_password, digest.clone())?;
        let replacement = hash(data.new_password)?;
        a.revoke_devices(&session.name, false)?;
        {
            let db = a.svc.store.conn();
            // Never hold the session table across a slow WAL commit. Account
            // changes, login and logout share the edit guard above.
            a.auth(&h)?;
            let changed = db
                .execute(
                    "UPDATE users SET hash=? WHERE name=? AND hash=?",
                    params![replacement, session.name, digest],
                )
                .map_err(internal)?;
            if changed != 1 {
                return Err(Code::UNAUTHORIZED);
            }
            a.invalidate(&session.name, Some(sid));
        }
        ok()
    })
    .await
}

async fn users(State(a): State<App>, h: HeaderMap) -> Api {
    storage(&a, move |a| {
        a.require_admin(&h)?;
        let db = a.svc.store.conn();
        a.require_admin(&h)?;
        let mut query = db
            .prepare("SELECT name,admin,cameras FROM users ORDER BY name")
            .map_err(internal)?;
        let mut users = vec![];
        for row in query
            .query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, bool>(1)?,
                    r.get::<_, String>(2)?,
                ))
            })
            .map_err(internal)?
        {
            let (name, admin, cameras) = row.map_err(internal)?;
            let cameras = serde_json::from_str::<Vec<String>>(&cameras).map_err(internal)?;
            let revision = a
                .revisions
                .lock()
                .unwrap()
                .entry(name.clone())
                .or_insert_with(id)
                .clone();
            users.push(json!({"name":name,"admin":admin,"cameras":cameras,"revision":revision}));
        }
        Ok(Json(Value::Array(users)))
    })
    .await
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct UserEdit {
    name: String,
    password: String,
    cameras: Vec<String>,
    admin: Option<bool>,
    current_password: Option<String>,
    revision: Option<String>,
}
async fn save_user(State(a): State<App>, h: HeaderMap, Json(v): Json<UserEdit>) -> Api {
    a.edit(&h, true)?;
    let admin = v.admin.unwrap_or(false);
    require(name_ok(&v.name) && v.cameras.len() <= 64 && (!admin || v.cameras.is_empty()))?;
    require(v.admin.is_some() || v.revision.is_none())?;
    account(&a, v.current_password.is_some(), move |a| {
        let actor = a.edit(&h, true)?;
        let old = a.user_role(&v.name, v.revision.as_deref())?;
        // Legacy requests without a role may upsert viewers only. With a
        // role, omitting the form token means create, never edit by name.
        if v.revision.is_none() && (old == Some(true) || (v.admin.is_some() && old.is_some())) {
            return Err(Code::CONFLICT);
        }
        if old.is_none() && v.password.is_empty() && v.admin.is_none() {
            return Err(Code::CONFLICT);
        }
        require(if v.password.is_empty() {
            old.is_some()
        } else {
            actor.name != v.name && password_ok(&v.password)
        })?;
        {
            let feeds = a.svc.feeds.lock().unwrap();
            require(v.cameras.iter().all(|cid| feeds.contains_key(cid)))?;
        }
        if admin || old == Some(true) {
            a.confirm_admin(&actor, v.current_password)?;
        }
        let digest = (!v.password.is_empty())
            .then(|| hash(v.password))
            .transpose()?;
        // A password change or deletion also invalidates the device's stored
        // account fingerprint. A role-only edit must revoke devices on disk
        // even if the notification service failed to start this time.
        if digest.is_none() && a.push.is_none() && crate::push::Push::registry_present(&a.svc.store)
        {
            return Err(Code::SERVICE_UNAVAILABLE);
        }
        let list = serde_json::to_string(&v.cameras).map_err(internal)?;
        if old.is_some() {
            a.revoke_devices(&v.name, old == Some(true) && !admin)?;
        }
        let db = a.svc.store.conn();
        a.edit(&h, true)?;
        let changed = if let Some(previous) = old {
            db.execute(
                "UPDATE users SET hash=coalesce(?1,hash), cameras=?2, admin=?3
                 WHERE name=?4 AND admin=?5 AND (admin=0 OR ?3=1 OR
                 EXISTS(SELECT 1 FROM users WHERE admin=1 AND name<>?4))",
                params![digest, list, admin, v.name, previous],
            )
        } else {
            db.execute(
                "INSERT INTO users(name,hash,admin,cameras) VALUES(?,?,?,?)
                 ON CONFLICT(name) DO NOTHING",
                params![v.name, digest, admin, list],
            )
        }
        .map_err(internal)?;
        if changed == 0 {
            return Err(Code::CONFLICT);
        }
        a.invalidate(&v.name, None);
        ok()
    })
    .await
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RemoveUser {
    name: String,
    current_password: Option<String>,
    revision: Option<String>,
}
async fn remove_user(State(a): State<App>, h: HeaderMap, Json(v): Json<RemoveUser>) -> Api {
    a.edit(&h, true)?;
    account(&a, v.current_password.is_some(), move |a| {
        let actor = a.edit(&h, true)?;
        let admin = a
            .user_role(&v.name, v.revision.as_deref())?
            .ok_or(Code::BAD_REQUEST)?;
        if admin {
            a.confirm_admin(&actor, v.current_password)?;
            if v.revision.is_none() {
                return Err(Code::PRECONDITION_FAILED);
            }
        }
        a.revoke_devices(&v.name, admin)?;
        let db = a.svc.store.conn();
        a.edit(&h, true)?;
        if db
            .execute(
                "DELETE FROM users WHERE name=?1 AND admin=?2 AND (admin=0 OR
             EXISTS(SELECT 1 FROM users WHERE admin=1 AND name<>?1))",
                params![v.name, admin],
            )
            .map_err(internal)?
            != 1
        {
            return Err(Code::CONFLICT);
        }
        a.invalidate(&v.name, None);
        ok()
    })
    .await
}
async fn cameras(State(a): State<App>, h: HeaderMap) -> Api {
    storage(&a, move |a| {
        let s = a.auth(&h)?;
        let mut list = Vec::new();
        let usage = a.svc.store.camera_usage().map_err(internal)?;
        for cam in a.svc.store.cameras().map_err(internal)? {
            if !s.sees(&cam.id) {
                continue;
            }
            let mut item = if let Some(feed) = a.svc.feeds.lock().unwrap().get(&cam.id) {
                json!(*feed.state.lock().unwrap())
            } else {
                let mut item = json!(cam);
                item["status"] = json!("storage");
                item
            };
            let (quota, used) = usage.get(&cam.id).copied().unwrap_or_default();
            item["quota_mb"] = json!(quota / crate::store::MB);
            item["used_mb"] = json!(used as f64 / crate::store::MB as f64);
            list.push(item);
        }
        Ok(Json(Value::Array(list)))
    })
    .await
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Edit {
    id: Option<String>,
    name: String,
    mode: String,
    #[serde(default)]
    paused: bool,
    zones: Vec<Vec<[f64; 2]>>,
    sensitivity: u8,
    local_exposure: Option<bool>,
    headlight_filter: Option<bool>,
    pre: u32,
    post: u32,
    priority: u8,
    days: u32,
    quota_mb: Option<i64>,
    url: Option<String>,
    username: Option<String>,
    password: Option<String>,
    sub_url: Option<String>,
}
fn rtsp(s: &str) -> Option<url::Url> {
    if s.len() > 2048 || s.chars().any(char::is_control) {
        return None;
    }
    url::Url::parse(s).ok().filter(|u| {
        u.scheme() == "rtsp"
            && u.has_host()
            && u.username().is_empty()
            && u.password().is_none()
            && u.fragment().is_none()
    })
}

fn camera_address(raw: &str) -> Api<String> {
    let url = rtsp(raw).ok_or(Code::SERVICE_UNAVAILABLE)?;
    let host = url.host().ok_or(Code::SERVICE_UNAVAILABLE)?;
    // RTSP is a non-special URL scheme. Its host can contain opaque text,
    // including percent-encoded credentials or path separators.
    if let url::Host::Domain(name) = host {
        let dns = name.strip_suffix('.').unwrap_or(name);
        if dns.len() > 253
            || !dns.split('.').all(|label| {
                (1..=63).contains(&label.len())
                    && label
                        .bytes()
                        .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
            })
        {
            return Err(Code::SERVICE_UNAVAILABLE);
        }
    }
    let port = url.port().unwrap_or(554);
    if port == 0 {
        return Err(Code::SERVICE_UNAVAILABLE);
    }
    Ok(format!("{host}:{port}"))
}

async fn connection(State(a): State<App>, h: HeaderMap, Path(cam): Path<String>) -> Api {
    a.require_admin(&h)?;
    let summary = storage(&a, move |a| {
        let store = &a.svc.store;
        let camera = store
            .cameras()
            .map_err(internal)?
            .into_iter()
            .find(|c| c.id == cam)
            .ok_or(Code::NOT_FOUND)?;
        let ep = store
            .endpoint(&camera)
            .map_err(|_| Code::SERVICE_UNAVAILABLE)?;
        let main = camera_address(&ep.url)?;
        let secondary = (!ep.sub_url.is_empty())
            .then(|| camera_address(&ep.sub_url))
            .transpose()?;
        Ok(Json(json!({
            "main": main,
            "secondary": secondary,
            "authenticated": !ep.username.is_empty() || !ep.password.is_empty()
        })))
    })
    .await;
    // Password and role changes may revoke this session during the disk read.
    a.require_admin(&h)?;
    summary
}
async fn update_camera(State(a): State<App>, h: HeaderMap, Json(data): Json<Edit>) -> Api {
    a.edit(&h, true)?;
    require(
        name_ok(&data.name)
            && matches!(data.mode.as_str(), "motion" | "continuous" | "off")
            && (1..=100).contains(&data.sensitivity)
            && (1..=10).contains(&data.priority)
            && data.pre <= 60
            && data.post <= 3600
            && data.days <= 3650
            && data
                .quota_mb
                .is_none_or(|n| (0..=1_000_000_000).contains(&n))
            && data.zones.len() <= 16
            && data.zones.iter().all(|z| {
                (3..=128).contains(&z.len()) && z.iter().flatten().all(|v| (0.0..=1.0).contains(v))
            }),
    )?;
    finish_edit(&a, apply_camera(a.clone(), h, data)).await
}

// Before the lock is acquired the request may be cancelled freely. Once a
// save starts, finish applying it under the same lock even if the HTTP
// client disconnects while the disk worker is busy.
async fn finish_edit(a: &App, job: impl Future<Output = Api> + Send + 'static) -> Api {
    let lock = a.edit.clone().lock_owned().await;
    tokio::spawn(async move {
        let _lock = lock;
        job.await
    })
    .await
    .map_err(internal)?
}

async fn apply_camera(a: App, h: HeaderMap, data: Edit) -> Api {
    let quota = data.quota_mb;
    let (cid, saved) = storage(&a, move |a| {
        a.edit(&h, true)?;
        let store = &a.svc.store;
        let all = store.cameras().map_err(internal)?;
        let (cid, mut ep, current) = if let Some(cid) = data.id {
            let c = all.iter().find(|c| c.id == cid).ok_or(Code::NOT_FOUND)?;
            (cid, store.endpoint(c).map_err(internal)?, Some(c))
        } else {
            require(all.len() < 64)?;
            (id(), Endpoint::default(), None)
        };
        let endpoint_changed = data.url.as_ref().is_some_and(|s| s != &ep.url)
            || data.sub_url.as_ref().is_some_and(|s| s != &ep.sub_url)
            || data.username.as_ref().is_some_and(|s| s != &ep.username)
            || data.password.as_ref().is_some_and(|s| s != &ep.password);
        if let Some(url) = data.url {
            ep.url = url
        }
        if let Some(url) = data.sub_url {
            ep.sub_url = url
        }
        if let Some(name) = data.username {
            ep.username = name
        }
        if let Some(password) = data.password {
            ep.password = password
        }
        require(
            rtsp(&ep.url).is_some()
                && (ep.sub_url.is_empty() || rtsp(&ep.sub_url).is_some())
                && ep.username.len() <= 512
                && ep.password.len() <= 1024,
        )?;
        let c = Camera {
            id: cid.clone(),
            name: data.name,
            mode: data.mode,
            paused: data.paused,
            zones: data.zones,
            sensitivity: data.sensitivity,
            local_exposure: data
                .local_exposure
                .unwrap_or_else(|| current.is_some_and(|c| c.local_exposure)),
            headlight_filter: data
                .headlight_filter
                .unwrap_or_else(|| current.is_some_and(|c| c.headlight_filter)),
            pre: data.pre,
            post: data.post,
            days: data.days,
            priority: data.priority,
            secret: current.map(|c| c.secret.clone()).unwrap_or_default(),
        };
        let saved = if let Some(quota) = data.quota_mb
            && current == Some(&c)
            && !endpoint_changed
            && a.svc.feeds.lock().unwrap().contains_key(&cid)
        {
            // The active writer reads the cap before every write. Changing only
            // this setting must not close a segment or interrupt the RTSP session.
            store.set_camera_quota(&cid, quota).map_err(internal)?;
            None
        } else {
            store
                .save_camera(&c, &ep, data.quota_mb)
                .map_err(internal)?;
            let saved = store
                .cameras()
                .map_err(internal)?
                .into_iter()
                .find(|c| c.id == cid)
                .ok_or(Code::INTERNAL_SERVER_ERROR)?;
            Some(saved)
        };
        Ok((cid, saved))
    })
    .await?;
    if let Some(saved) = saved {
        a.svc.start(saved).await.map_err(internal)?;
    }
    if quota.is_some_and(|n| n > 0) {
        let app = a.clone();
        let camera = cid.clone();
        // The maintenance loop retries if the disk queue is full.
        tokio::spawn(async move {
            if storage(&app, move |a| {
                a.svc.store.maintain_camera(&camera).map_err(internal)
            })
            .await
            .is_err()
            {
                eprintln!("archive: camera rotation will retry");
            }
        });
    }
    Ok(Json(json!({"id":cid})))
}
async fn snapshot(State(a): State<App>, h: HeaderMap, Path(cam): Path<String>) -> Api<Response> {
    let feed = a.feed(&h, &cam)?;
    let (t, data) = feed
        .preview
        .lock()
        .unwrap()
        .clone()
        .ok_or(Code::SERVICE_UNAVAILABLE)?;
    Ok((
        [
            ("Content-Type", "image/jpeg".to_owned()),
            ("X-Time", t.to_string()),
        ],
        data,
    )
        .into_response())
}
async fn live(State(a): State<App>, h: HeaderMap, Path(cam): Path<String>) -> Api<Response> {
    let feed = a.feed(&h, &cam)?;
    Ok(stream::live(feed, move || a.auth(&h).is_ok_and(|s| s.sees(&cam))).await)
}
#[derive(Deserialize)]
struct Range {
    camera: String,
    from: i64,
    to: i64,
}
impl Range {
    fn check(&self, a: &App, h: &HeaderMap) -> Api<()> {
        a.auth(h)?.allow(&self.camera)?;
        require(self.from >= 0 && self.to > self.from && self.to - self.from <= 32 * 86400000)
    }
}
async fn archive(State(a): State<App>, h: HeaderMap, Query(q): Query<Range>) -> Api {
    storage(&a, move |a| {
        q.check(a, &h)?;
        Ok(Json(json!(
            a.svc
                .store
                .clips(&q.camera, q.from, q.to)
                .map_err(internal)?
        )))
    })
    .await
}
async fn events(State(a): State<App>, h: HeaderMap, Query(q): Query<Range>) -> Api {
    storage(&a, move |a| {
        q.check(a, &h)?;
        Ok(Json(json!(
            a.svc
                .store
                .events(&q.camera, q.from, q.to)
                .map_err(internal)?
        )))
    })
    .await
}
async fn notifications(State(a): State<App>, h: HeaderMap) -> Api {
    storage(&a, move |a| {
        let user = a.auth(&h)?;
        let mut list = Vec::new();
        for cam in a.svc.store.cameras().map_err(internal)? {
            if user.sees(&cam.id) {
                list.extend(
                    a.svc
                        .store
                        .events(&cam.id, now() - 86400000, now() + 1)
                        .map_err(internal)?,
                );
            }
        }
        list.sort_unstable_by_key(|e| std::cmp::Reverse(e.start));
        list.truncate(128);
        Ok(Json(json!(list)))
    })
    .await
}
async fn video(State(a): State<App>, h: HeaderMap, Path(id): Path<String>) -> Api<Response> {
    let s = a.auth(&h)?;
    let (cam, file) = storage(&a, move |a| {
        let c = a
            .svc
            .store
            .clip(&id)
            .map_err(internal)?
            .ok_or(Code::NOT_FOUND)?;
        s.allow(&c.camera)?;
        let file = a.svc.store.file(&c).map_err(|_| Code::NOT_FOUND)?;
        Ok((c.camera, file))
    })
    .await?;
    a.auth(&h)?.allow(&cam)?;
    Ok(stream::video(file, h).await)
}
#[derive(Deserialize)]
struct Position {
    at: u64,
}

async fn video_snapshot(
    State(a): State<App>,
    h: HeaderMap,
    Path(id): Path<String>,
    Query(q): Query<Position>,
) -> Api<Response> {
    let s = a.auth(&h)?;
    // Keep the permit with the CPU work even if a browser abandons a seek.
    let permit = a
        .preview
        .clone()
        .try_acquire_owned()
        .map_err(|_| Code::TOO_MANY_REQUESTS)?;
    let (clip, offset, image) = storage(&a, move |a| {
        let _permit = permit;
        let clip = a
            .svc
            .store
            .clip(&id)
            .map_err(internal)?
            .ok_or(Code::NOT_FOUND)?;
        s.allow(&clip.camera)?;
        require(q.at <= clip.end.abs_diff(clip.start))?;
        let file = a.svc.store.file(&clip).map_err(|_| Code::NOT_FOUND)?;
        let (offset, image) =
            crate::media::snapshot(file, q.at).map_err(|_| Code::SERVICE_UNAVAILABLE)?;
        Ok((clip, offset, image))
    })
    .await?;
    a.auth(&h)?.allow(&clip.camera)?;
    let time = clip.start.saturating_add(offset as i64);
    Ok((
        [
            ("Content-Type", "image/jpeg".to_owned()),
            ("X-Time", time.to_string()),
            ("Cache-Control", "private, no-store".to_owned()),
        ],
        image,
    )
        .into_response())
}
#[derive(Deserialize)]
struct Protect {
    protected: bool,
}
async fn protect(
    State(a): State<App>,
    h: HeaderMap,
    Path(id): Path<String>,
    Json(data): Json<Protect>,
) -> Api {
    a.edit(&h, true)?;
    account(&a, false, move |a| {
        a.edit(&h, true)?;
        if a.svc
            .store
            .conn()
            .execute(
                "UPDATE clips SET protected=? WHERE id=?",
                params![data.protected, id],
            )
            .map_err(internal)?
            == 0
        {
            return Err(Code::NOT_FOUND);
        }
        ok()
    })
    .await
}
fn resident_kib() -> Option<u64> {
    std::fs::read_to_string("/proc/self/status")
        .ok()?
        .lines()
        .find_map(|line| {
            line.strip_prefix("VmRSS:")?
                .split_whitespace()
                .next()?
                .parse()
                .ok()
        })
}

async fn system(State(a): State<App>, h: HeaderMap) -> Api {
    storage(&a, move |a| {
        if !a.auth(&h)?.admin {
            return Err(Code::FORBIDDEN);
        }
        let store = &a.svc.store;
        let (quota, reserve, used) = store.usage().map_err(internal)?;
        Ok(Json(json!({
            "quota_mb":quota/1000000,"reserve_mb":reserve/1000000,
            "used_mb":used as f64 / crate::store::MB as f64,
            "free_mb":store.free().unwrap_or(0)/1000000,"ready":store.ready(),
            "version":env!("CARGO_PKG_VERSION"),"resident_kib":resident_kib(),
            "hevc":cfg!(feature="hevc"),"uptime":a.svc.started.elapsed().as_secs()
        })))
    })
    .await
}
#[derive(Deserialize)]
struct Limits {
    quota_mb: i64,
    reserve_mb: i64,
}
async fn limits(State(a): State<App>, h: HeaderMap, Json(q): Json<Limits>) -> Api {
    a.edit(&h, true)?;
    account(&a, false, move |a| {
        a.edit(&h, true)?;
        require(
            (1..=1_000_000_000).contains(&q.quota_mb)
                && (0..=1_000_000_000).contains(&q.reserve_mb),
        )?;
        a.svc
            .store
            .conn()
            .execute(
                "UPDATE limits SET quota=?,reserve=?",
                params![q.quota_mb * 1000000, q.reserve_mb * 1000000],
            )
            .map_err(internal)?;
        ok()
    })
    .await
}
async fn headers(req: Request, next: Next) -> Response {
    if req
        .headers()
        .get("sec-fetch-site")
        .is_some_and(|s| s == "cross-site")
        && req.uri().path().starts_with("/api/")
    {
        return Code::FORBIDDEN.into_response();
    }
    let mut res = next.run(req).await;
    for (name, value) in [
        ("cache-control", "no-store"),
        ("x-content-type-options", "nosniff"),
        ("referrer-policy", "no-referrer"),
        (
            "content-security-policy",
            "default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' blob: data:; media-src 'self' blob:; worker-src 'self'; base-uri 'none'; frame-ancestors 'self'; object-src 'none'; form-action 'self'",
        ),
    ] {
        res.headers_mut()
            .insert(name, HeaderValue::from_static(value));
    }
    res
}
async fn push_info(State(a): State<App>, h: HeaderMap) -> Api {
    let session = a.auth(&h)?;
    let device = h.get("X-Push-Device").and_then(|v| v.to_str().ok());
    require(device.is_none_or(valid_id))?;
    let info = a
        .push
        .as_ref()
        .ok_or(Code::SERVICE_UNAVAILABLE)?
        .info(&session.name, device)
        .await?;
    a.auth(&h)?;
    Ok(Json(info))
}
async fn push_update(
    State(a): State<App>,
    h: HeaderMap,
    Json(data): Json<crate::push::Command>,
) -> Api {
    // Test delivery checks the current account and can wait for an external
    // service. Keep that network wait outside the account edit lock.
    if matches!(data, crate::push::Command::Test { .. }) {
        return apply_push(a, h, data).await;
    }
    // A queued subscription must not bind to a replacement account after
    // a password change or deletion has revoked the original session.
    a.edit(&h, false)?;
    finish_edit(&a, apply_push(a.clone(), h, data)).await
}

async fn apply_push(a: App, h: HeaderMap, data: crate::push::Command) -> Api {
    let session = a.edit(&h, false)?;
    a.push
        .as_ref()
        .ok_or(Code::SERVICE_UNAVAILABLE)?
        .update(&session.name, data)
        .await
        .map(Json)
}
fn server(svc: Arc<Service>, secure: bool) -> App {
    let cookie = if secure {
        // Login, setup and logout are siblings under api/. Let the browser
        // derive the path from the external URL, before proxy rewriting.
        // This scopes cookies to /api or /opennvr/api, never the DSM root.
        "HttpOnly; Secure; SameSite=Strict"
    } else {
        "Path=/; HttpOnly; SameSite=Strict"
    };
    Arc::new(Server {
        push: crate::push::Push::start(svc.store.clone()).ok(),
        sessions: Mutex::new(restore_sessions(&svc.store).unwrap_or_default()),
        svc,
        revisions: Default::default(),
        attempts: Default::default(),
        hashing: Arc::new(Semaphore::new(2)),
        storage: Arc::new(Semaphore::new(STORAGE_JOBS)),
        preview: Arc::new(Semaphore::new(1)),
        edit: Default::default(),
        cookie: cookie.into(),
    })
}

pub fn router(svc: Arc<Service>, secure: bool) -> Router {
    let app = server(svc, secure);
    Router::new()
        .route("/api/session", get(session))
        .route("/api/setup", post(setup))
        .route("/api/login", post(login))
        .route("/api/logout", post(logout))
        .route("/api/password", post(change_password))
        .route("/api/users", get(users).post(save_user))
        .route("/api/users/remove", post(remove_user))
        .route("/api/cameras", get(cameras).post(update_camera))
        .route("/api/cameras/{id}/connection", get(connection))
        .route("/api/cameras/{id}/snapshot", get(snapshot))
        .route("/api/cameras/{id}/live", get(live))
        .route("/api/archive", get(archive))
        .route("/api/events", get(events))
        .route("/api/notifications", get(notifications))
        .route("/api/push", get(push_info).post(push_update))
        .route("/api/video/{id}", get(video))
        .route("/api/video/{id}/snapshot", get(video_snapshot))
        .route("/api/video/{id}/protect", post(protect))
        .route("/api/system", get(system).post(limits))
        .fallback(asset)
        .layer(DefaultBodyLimit::max(64 * 1024))
        .layer(middleware::from_fn(headers))
        .with_state(app)
}
async fn asset(req: Request) -> Response {
    macro_rules! file {
        ($s:literal,$mime:literal) => {
            (
                [(header::CONTENT_TYPE, $mime)],
                Body::from(&include_bytes!(concat!("../ui/", $s))[..]),
            )
                .into_response()
        };
    }
    match req.uri().path() {
        "/" | "/index.html" => file!("index.html", "text/html; charset=utf-8"),
        "/app.js" => file!("app.js", "application/javascript"),
        "/notifications.js" => file!("notifications.js", "application/javascript"),
        "/archive.js" => file!("archive.js", "application/javascript"),
        "/live.js" => file!("live.js", "application/javascript"),
        "/sw.js" => file!("sw.js", "application/javascript"),
        "/style.css" => file!("style.css", "text/css"),
        "/icon.svg" => file!("icon.svg", "image/svg+xml"),
        "/manifest.webmanifest" => file!("manifest.webmanifest", "application/manifest+json"),
        _ => Code::NOT_FOUND.into_response(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        source::{self, Event, Input},
        store::Store,
    };
    use std::{
        fs,
        io::{BufRead, BufReader},
        os::unix::fs::PermissionsExt,
        process::{Child, Command, Stdio},
    };
    use tokio::{
        sync::{mpsc, oneshot, watch},
        time::timeout,
    };

    struct Fixture(Child);

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    fn authorized() -> (tempfile::TempDir, App, HeaderMap) {
        let dir = tempfile::Builder::new()
            .permissions(fs::Permissions::from_mode(0o700))
            .tempdir()
            .unwrap();
        let db = Arc::new(Store::open(dir.path()).unwrap());
        let app = server(Arc::new(Service::new(db)), false);
        assert!(app.push.is_some());
        let mut h = HeaderMap::new();
        let issued = issue(&app, "synthetic".into(), true, vec![], None).unwrap();
        h.insert(header::COOKIE, issued.headers()[header::SET_COOKIE].clone());

        h.insert("X-CSRF", app.auth(&h).unwrap().csrf.parse().unwrap());
        (dir, app, h)
    }

    #[test]
    fn remembered_sessions_require_an_unexpired_ticket_and_current_grants() {
        let dir = tempfile::Builder::new()
            .permissions(fs::Permissions::from_mode(0o700))
            .tempdir()
            .unwrap();
        let store = Store::open(dir.path()).unwrap();
        store
            .conn()
            .execute("INSERT INTO users VALUES('reader','synthetic',0,'[]')", [])
            .unwrap();
        let sid = id();
        let mut ticket = sessions::Ticket {
            key: Sha256::digest(&sid).into(),
            name: "reader".into(),
            csrf: id(),
            account: sessions::account("synthetic", false, "[]"),
            until: now() - 1,
        };
        store.save_tickets(&[&ticket]).unwrap();
        assert!(restore_sessions(&store).unwrap().is_empty());
        ticket.until = now() + REMEMBER_TTL.as_millis() as i64 + 60_000;
        store.save_tickets(&[&ticket]).unwrap();
        assert!(restore_sessions(&store).unwrap().is_empty());
        ticket.until = now() + 60_000;
        store.save_tickets(&[&ticket]).unwrap();
        let restored = restore_sessions(&store).unwrap();
        let session = &restored[&ticket.key];
        assert!(session.active());
        assert!(session.expires <= Instant::now() + Duration::from_secs(60));
        assert_eq!(session.csrf, ticket.csrf);
        for update in [
            "UPDATE users SET admin=1",
            "UPDATE users SET admin=0,cameras='[\"synthetic\"]'",
            "UPDATE users SET cameras='[]',hash='replacement'",
            "DELETE FROM users",
        ] {
            store.conn().execute(update, []).unwrap();
            assert!(restore_sessions(&store).unwrap().is_empty());
        }
    }

    async fn stall_database(
        app: &App,
    ) -> (std::sync::mpsc::Sender<()>, std::thread::JoinHandle<bool>) {
        let db = app.svc.store.clone();
        // Hold the real mutex used for a WAL commit. A wall-clock watchdog
        // releases it on regression even if the current Tokio thread hangs.
        let (locked, ready) = oneshot::channel();
        let (release, wait) = std::sync::mpsc::channel();
        let writer = std::thread::spawn(move || {
            let _guard = db.conn();
            locked.send(()).unwrap();
            wait.recv_timeout(Duration::from_secs(12)).is_ok()
        });
        ready.await.unwrap();
        (release, writer)
    }

    #[tokio::test]
    async fn revoked_session_cannot_read_camera_address_after_a_disk_wait() {
        let (_dir, app, headers) = authorized();
        let camera: Camera = serde_json::from_value(json!({
            "id":id(), "name":"Synthetic", "mode":"off", "paused":true,
            "zones":[], "sensitivity":50, "pre":1, "post":1, "priority":1, "days":0
        }))
        .unwrap();
        let endpoint = Endpoint {
            url: "rtsp://camera.invalid/stream".into(),
            ..Default::default()
        };
        app.svc.store.save_camera(&camera, &endpoint, None).unwrap();
        let (release, writer) = stall_database(&app).await;
        let mut request = std::pin::pin!(connection(State(app.clone()), headers, Path(camera.id)));
        assert!(futures_util::poll!(&mut request).is_pending());
        app.invalidate("synthetic", None);
        release.send(()).unwrap();
        assert!(writer.join().unwrap());
        assert_eq!(request.await.unwrap_err(), Code::UNAUTHORIZED);
    }

    #[test]
    fn camera_address_rejects_opaque_hosts_and_embedded_credentials() {
        for raw in [
            "rtsp://camera.invalid%2Fstream/one",
            "rtsp://camera.invalid%40other.invalid/stream",
            "rtsp://camera.invalid@other.invalid/stream",
            "rtsp://camera.invalid:0/stream",
            "http://camera.invalid/stream",
        ] {
            assert_eq!(camera_address(raw), Err(Code::SERVICE_UNAVAILABLE));
        }
    }

    #[tokio::test]
    async fn revoked_session_cannot_change_queued_push_subscription() {
        let (_dir, app, headers) = authorized();
        let edit = app.edit.lock().await;
        let mut request = std::pin::pin!(push_update(
            State(app.clone()),
            headers,
            Json(crate::push::Command::Unsubscribe { id: id() }),
        ));
        assert!(futures_util::poll!(&mut request).is_pending());
        app.sessions.lock().unwrap().clear();
        drop(edit);
        assert_eq!(request.await.unwrap_err(), Code::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn camera_edits_preserve_omitted_light_filters_independently() {
        let (_dir, app, headers) = authorized();
        let mut fields = json!({
            "name":"Synthetic", "mode":"motion", "paused":true,
            "url":"rtsp://camera.invalid/stream", "zones":[],
            "sensitivity":50, "pre":1, "post":1, "priority":1, "days":0
        });
        for (change, headlights, exposure) in [
            (None, false, false),
            (Some(("headlight_filter", true)), true, false),
            (Some(("local_exposure", true)), true, true),
            (Some(("headlight_filter", false)), false, true),
        ] {
            let mut edit = fields.clone();
            if let Some((field, value)) = change {
                edit[field] = json!(value);
            }
            let body = Json(serde_json::from_value(edit).unwrap());
            let saved = update_camera(State(app.clone()), headers.clone(), body)
                .await
                .unwrap();
            fields["id"] = saved.0["id"].clone();
            let stored = app.svc.store.cameras().unwrap();
            assert_eq!(stored.len(), 1);
            assert_eq!(stored[0].headlight_filter, headlights);
            assert_eq!(stored[0].local_exposure, exposure);
            let listed = cameras(State(app.clone()), headers.clone()).await.unwrap();
            assert_eq!(listed.0[0]["headlight_filter"], headlights);
            assert_eq!(listed.0[0]["local_exposure"], exposure);
        }
    }

    #[tokio::test]
    async fn disconnected_camera_edit_still_applies_the_committed_settings() {
        let (_dir, app, headers) = authorized();
        let data = serde_json::from_value(json!({
            "name":"Synthetic", "mode":"continuous", "paused":true,
            "url":"rtsp://camera.invalid/stream", "zones":[],
            "sensitivity":50, "pre":1, "post":1, "priority":1, "days":0
        }))
        .unwrap();
        let (release, writer) = stall_database(&app).await;
        let request = tokio::spawn(update_camera(State(app.clone()), headers, Json(data)));
        timeout(Duration::from_secs(3), async {
            while app.storage.available_permits() == STORAGE_JOBS {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        request.abort();
        assert!(request.await.unwrap_err().is_cancelled());
        release.send(()).unwrap();
        assert!(writer.join().unwrap());
        let _edit = timeout(Duration::from_secs(5), app.edit.lock())
            .await
            .unwrap();
        let saved = app.svc.store.cameras().unwrap();
        assert_eq!(saved.len(), 1);
        let feed = app.svc.feeds.lock().unwrap()[&saved[0].id].clone();
        let state = feed.state.lock().unwrap();
        assert!(state.config == saved[0]);
        assert_eq!(state.status, "paused");
    }

    // One network worker makes even a single synchronous DB wait observable.
    #[tokio::test(flavor = "current_thread")]
    #[ignore = "requires python3 and ffmpeg with libx264"]
    async fn a_stalled_index_does_not_stop_rtsp_timers_or_active_sessions() {
        let (_dir, app, h) = authorized();
        let mut camera = Fixture(
            Command::new("python3")
                .args(["tests/rtsp_fixture.py", "--port", "0"])
                .stdout(Stdio::piped())
                .spawn()
                .unwrap(),
        );
        let mut line = String::new();
        BufReader::new(camera.0.stdout.take().unwrap())
            .read_line(&mut line)
            .unwrap();
        let port: u16 = line.trim().parse().unwrap();
        let input = Input {
            url: format!("rtsp://127.0.0.1:{port}/stream"),
            username: String::new(),
            password: String::new(),
        };

        let (release, writer) = stall_database(&app).await;
        let login = tokio::spawn(login(
            State(app.clone()),
            Json(Login {
                name: "synthetic".into(),
                password: id(),
                token: None,
                remember: false,
            }),
        ));
        let mut readers: Vec<_> = (1..STORAGE_JOBS)
            .map(|_| tokio::spawn(cameras(State(app.clone()), h.clone())))
            .collect();
        timeout(Duration::from_secs(3), async {
            while app.storage.available_permits() != 0 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        // Cancelled HTTP clients still count until their disk job finishes.
        readers.pop().unwrap().abort();
        tokio::task::yield_now().await;
        assert_eq!(
            system(State(app.clone()), h.clone()).await.unwrap_err(),
            Code::SERVICE_UNAVAILABLE
        );
        let (tx, mut rx) = mpsc::channel(8);
        let (stop, stop_rx) = watch::channel(false);
        let (_network, wake) = watch::channel(0);
        let input_task = tokio::spawn(source::run(input, tx, stop_rx, wake));
        // Cover the push cursor's scheduled two-second poll as well.
        timeout(Duration::from_secs(7), async {
            let timer = tokio::spawn(tokio::time::sleep(Duration::from_millis(100)));
            for n in 0..26 {
                let Some(Event::Frame(frame)) = rx.recv().await else {
                    panic!("stream interrupted while SQLite is busy");
                };
                assert_eq!(frame.pts, n * 9000);
            }
            assert!(timer.is_finished());
            assert!(
                session(State(app.clone()), h).await.unwrap().0["user"]["admin"]
                    .as_bool()
                    .unwrap()
            );
        })
        .await
        .unwrap();
        assert!(!writer.is_finished());
        release.send(()).unwrap();
        assert!(writer.join().unwrap());
        stop.send(true).unwrap();
        input_task.await.unwrap();
        for r in readers {
            assert!(r.await.unwrap().is_ok());
        }
        assert_eq!(login.await.unwrap().unwrap_err(), Code::FORBIDDEN);
    }
}
