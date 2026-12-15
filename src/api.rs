//! All routes are relative to the application. DSM terminates TLS and strips the prefix.
use crate::{
    recorder::{Feed, Service},
    store::{Camera, Endpoint, id, now, private_file, valid_id},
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

#[derive(Clone)]
struct Session {
    name: String,
    admin: bool,
    cameras: Vec<String>,
    csrf: String,
    expires: Instant,
}
impl Session {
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
    sessions: Mutex<HashMap<String, Session>>,
    attempts: Mutex<VecDeque<Instant>>,
    hashing: Semaphore,
    preview: Arc<Semaphore>,
    edit: tokio::sync::Mutex<()>,
    cookie: String,
}
fn cookie(headers: &HeaderMap) -> Option<&str> {
    headers
        .get(header::COOKIE)?
        .to_str()
        .ok()?
        .split(';')
        .find_map(|s| s.trim().strip_prefix("opennvr_sid="))
}
impl Server {
    fn auth(&self, h: &HeaderMap) -> Api<Session> {
        let sessions = self.sessions.lock().unwrap();
        sessions
            .get(cookie(h).ok_or(Code::UNAUTHORIZED)?)
            .filter(|s| s.expires > Instant::now())
            .cloned()
            .ok_or(Code::UNAUTHORIZED)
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
async fn session(State(a): State<App>, h: HeaderMap) -> Api {
    Ok(Json(match a.auth(&h) {
        Ok(s) => s.view(),
        Err(_) => json!({"user":null,"setup":a.setup()?,"csrf":""}),
    }))
}
async fn hash(password: String) -> Api<String> {
    tokio::task::spawn_blocking(move || {
        Argon2::default()
            .hash_password(password.as_bytes(), &SaltString::generate(&mut OsRng))
            .map(|h| h.to_string())
            .map_err(internal)
    })
    .await
    .map_err(internal)?
}

async fn verify(password: String, digest: String) -> Api<()> {
    let verified = tokio::task::spawn_blocking(move || {
        PasswordHash::new(&digest).is_ok_and(|hash| {
            Argon2::default()
                .verify_password(password.as_bytes(), &hash)
                .is_ok()
        })
    })
    .await
    .map_err(internal)?;
    if verified {
        Ok(())
    } else {
        Err(Code::FORBIDDEN)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Login {
    name: String,
    password: String,
    token: Option<String>,
}
async fn setup(State(a): State<App>, Json(data): Json<Login>) -> Api<Response> {
    a.limit()?;
    let _permit = a
        .hashing
        .try_acquire()
        .map_err(|_| Code::TOO_MANY_REQUESTS)?;
    let _lock = a.edit.lock().await;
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
    let digest = hash(data.password).await?;
    a.svc
        .store
        .conn()
        .execute(
            "INSERT INTO users VALUES(?,?,1,'[]')",
            params![data.name, digest],
        )
        .map_err(internal)?;
    let _ = std::fs::remove_file(path);
    issue(&a, data.name, true, vec![])
}
async fn login(State(a): State<App>, Json(data): Json<Login>) -> Api<Response> {
    a.limit()?;
    let _permit = a
        .hashing
        .try_acquire()
        .map_err(|_| Code::TOO_MANY_REQUESTS)?;
    let _lock = a.edit.lock().await;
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
        let _ = hash(data.password).await;
        return Err(Code::FORBIDDEN);
    };
    verify(data.password, digest).await?;
    issue(
        &a,
        data.name,
        admin,
        serde_json::from_str(&list).map_err(internal)?,
    )
}
fn issue(a: &App, name: String, admin: bool, cameras: Vec<String>) -> Api<Response> {
    let mut sessions = a.sessions.lock().unwrap();
    sessions.retain(|_, s| s.expires > Instant::now());
    if sessions.len() >= 128 {
        return Err(Code::TOO_MANY_REQUESTS);
    }
    let sid = id();
    let s = Session {
        name,
        admin,
        cameras,
        csrf: id(),
        expires: Instant::now() + Duration::from_secs(43200),
    };
    let response = (
        [(
            header::SET_COOKIE,
            format!("opennvr_sid={sid}; Max-Age=43200; {}", a.cookie),
        )],
        Json(s.view()),
    )
        .into_response();
    sessions.insert(sid, s);
    Ok(response)
}
async fn logout(State(a): State<App>, h: HeaderMap) -> Api<Response> {
    a.edit(&h, false)?;
    a.sessions.lock().unwrap().remove(cookie(&h).unwrap());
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
    let session = a.edit(&h, false)?;
    let sid = cookie(&h).ok_or(Code::UNAUTHORIZED)?;
    require(password_ok(&data.new_password))?;
    a.limit()?;
    let _permit = a
        .hashing
        .try_acquire()
        .map_err(|_| Code::TOO_MANY_REQUESTS)?;
    // Login holds this same lock from reading the digest through issuing a
    // cookie. Any login with the old password must finish before revocation.
    let _lock = a.edit.lock().await;
    a.auth(&h)?;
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
    verify(data.current_password, digest.clone()).await?;
    let replacement = hash(data.new_password).await?;
    {
        let db = a.svc.store.conn();
        let mut sessions = a.sessions.lock().unwrap();
        // Logout and expiration can occur while Argon2 runs. Check validity
        // again and keep the session table locked across commit + revocation.
        if !sessions.get(sid).is_some_and(|s| {
            s.expires > Instant::now() && s.name == session.name && s.csrf == session.csrf
        }) {
            return Err(Code::UNAUTHORIZED);
        }
        let changed = db
            .execute(
                "UPDATE users SET hash=? WHERE name=? AND hash=?",
                params![replacement, session.name, digest],
            )
            .map_err(internal)?;
        if changed != 1 {
            return Err(Code::UNAUTHORIZED);
        }
        sessions.retain(|id, s| id == sid || s.name != session.name);
    }
    if let Some(push) = &a.push {
        push.revoke(&session.name);
    }
    ok()
}

async fn users(State(a): State<App>, h: HeaderMap) -> Api {
    if !a.auth(&h)?.admin {
        return Err(Code::FORBIDDEN);
    }
    let db = a.svc.store.conn();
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
        users.push(json!({"name":name,"admin":admin,"cameras":serde_json::from_str::<Vec<String>>(&cameras).map_err(internal)?}));
    }
    Ok(Json(Value::Array(users)))
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Viewer {
    name: String,
    password: String,
    cameras: Vec<String>,
}
async fn viewer(State(a): State<App>, h: HeaderMap, Json(v): Json<Viewer>) -> Api {
    a.edit(&h, true)?;
    let _lock = a.edit.lock().await;
    require(
        name_ok(&v.name)
            && v.cameras.len() <= 64
            && v.cameras
                .iter()
                .all(|id| a.svc.feeds.lock().unwrap().contains_key(id)),
    )?;
    let list = serde_json::to_string(&v.cameras).map_err(internal)?;
    let changed=if v.password.is_empty(){
        a.svc.store.conn().execute("UPDATE users SET cameras=? WHERE name=? AND admin=0",params![list,v.name])
    }else{
        require(password_ok(&v.password))?;
        let digest=hash(v.password).await?;
        a.svc.store.conn().execute("INSERT INTO users VALUES(?,?,0,?) ON CONFLICT(name) DO UPDATE SET hash=excluded.hash,cameras=excluded.cameras WHERE admin=0",params![v.name,digest,list])
    }.map_err(internal)?;
    if changed == 0 {
        return Err(Code::CONFLICT);
    }
    a.sessions.lock().unwrap().retain(|_, s| s.name != v.name);
    if let Some(push) = &a.push {
        push.revoke(&v.name);
    }
    ok()
}
#[derive(Deserialize)]
struct Name {
    name: String,
}
async fn remove_user(State(a): State<App>, h: HeaderMap, Json(v): Json<Name>) -> Api {
    a.edit(&h, true)?;
    let _lock = a.edit.lock().await;
    require(
        a.svc
            .store
            .conn()
            .execute("DELETE FROM users WHERE name=? AND admin=0", [&v.name])
            .map_err(internal)?
            == 1,
    )?;
    a.sessions.lock().unwrap().retain(|_, s| s.name != v.name);
    if let Some(push) = &a.push {
        push.revoke(&v.name);
    }
    ok()
}
async fn cameras(State(a): State<App>, h: HeaderMap) -> Api {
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
fn rtsp(s: &str) -> bool {
    s.len() <= 2048
        && !s.chars().any(char::is_control)
        && url::Url::parse(s).is_ok_and(|u| {
            u.scheme() == "rtsp"
                && u.has_host()
                && u.username().is_empty()
                && u.password().is_none()
                && u.fragment().is_none()
        })
}
async fn update_camera(State(a): State<App>, h: HeaderMap, Json(data): Json<Edit>) -> Api {
    a.edit(&h, true)?;
    let _lock = a.edit.lock().await;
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
        rtsp(&ep.url)
            && (ep.sub_url.is_empty() || rtsp(&ep.sub_url))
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
        pre: data.pre,
        post: data.post,
        days: data.days,
        priority: data.priority,
        secret: current.map(|c| c.secret.clone()).unwrap_or_default(),
    };
    if let Some(quota) = data.quota_mb
        && current == Some(&c)
        && !endpoint_changed
        && a.svc.feeds.lock().unwrap().contains_key(&cid)
    {
        // The active writer reads the cap before every write. Changing only
        // this setting must not close a segment or interrupt the RTSP session.
        store.set_camera_quota(&cid, quota).map_err(internal)?;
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
        a.svc.start(saved).await.map_err(internal)?;
    }
    if data.quota_mb.is_some_and(|n| n > 0) {
        let store = store.clone();
        let camera = cid.clone();
        // Paused cameras have no active writer to run local rotation.
        tokio::task::spawn_blocking(move || {
            if store.maintain_camera(&camera).is_err() {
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
    q.check(&a, &h)?;
    Ok(Json(json!(
        a.svc
            .store
            .clips(&q.camera, q.from, q.to)
            .map_err(internal)?
    )))
}
async fn events(State(a): State<App>, h: HeaderMap, Query(q): Query<Range>) -> Api {
    q.check(&a, &h)?;
    Ok(Json(json!(
        a.svc
            .store
            .events(&q.camera, q.from, q.to)
            .map_err(internal)?
    )))
}
async fn notifications(State(a): State<App>, h: HeaderMap) -> Api {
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
}
async fn video(State(a): State<App>, h: HeaderMap, Path(id): Path<String>) -> Api<Response> {
    let s = a.auth(&h)?;
    let c = a
        .svc
        .store
        .clip(&id)
        .map_err(internal)?
        .ok_or(Code::NOT_FOUND)?;
    s.allow(&c.camera)?;
    let file = a.svc.store.file(&c).map_err(|_| Code::NOT_FOUND)?;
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
    let clip = a
        .svc
        .store
        .clip(&id)
        .map_err(internal)?
        .ok_or(Code::NOT_FOUND)?;
    s.allow(&clip.camera)?;
    require(q.at <= clip.end.abs_diff(clip.start))?;
    // Keep the permit with the CPU work even if a browser abandons a seek.
    let permit = a
        .preview
        .clone()
        .try_acquire_owned()
        .map_err(|_| Code::TOO_MANY_REQUESTS)?;
    let file = a.svc.store.file(&clip).map_err(|_| Code::NOT_FOUND)?;
    let (offset, image) = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        crate::media::snapshot(file, q.at)
    })
    .await
    .map_err(internal)?
    .map_err(|_| Code::SERVICE_UNAVAILABLE)?;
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
    if !a.auth(&h)?.admin {
        return Err(Code::FORBIDDEN);
    }
    let store = &a.svc.store;
    let (quota, reserve, used) = store.usage().map_err(internal)?;
    Ok(Json(
        json!({"quota_mb":quota/1000000,"reserve_mb":reserve/1000000,"used_mb":used as f64 / crate::store::MB as f64,
        "free_mb":store.free().unwrap_or(0)/1000000,"ready":store.ready(),"version":env!("CARGO_PKG_VERSION"),
        "resident_kib":resident_kib(),"hevc":cfg!(feature="hevc"),"uptime":a.svc.started.elapsed().as_secs()}),
    ))
}
#[derive(Deserialize)]
struct Limits {
    quota_mb: i64,
    reserve_mb: i64,
}
async fn limits(State(a): State<App>, h: HeaderMap, Json(q): Json<Limits>) -> Api {
    a.edit(&h, true)?;
    require(
        (1..=1_000_000_000).contains(&q.quota_mb) && (0..=1_000_000_000).contains(&q.reserve_mb),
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
    a.auth(&h)?;
    Ok(Json(
        a.push.as_ref().ok_or(Code::SERVICE_UNAVAILABLE)?.info(),
    ))
}
async fn push_update(
    State(a): State<App>,
    h: HeaderMap,
    Json(data): Json<crate::push::Command>,
) -> Api {
    let session = a.edit(&h, false)?;
    a.push
        .as_ref()
        .ok_or(Code::SERVICE_UNAVAILABLE)?
        .update(&session.name, data)
        .await
        .map(Json)
}
pub fn router(svc: Arc<Service>, secure: bool) -> Router {
    let cookie = if secure {
        // Login, setup and logout are siblings under api/. Let the browser
        // derive the path from the external URL, before proxy rewriting.
        // This scopes cookies to /api or /opennvr/api, never the DSM root.
        "HttpOnly; Secure; SameSite=Strict"
    } else {
        "Path=/; HttpOnly; SameSite=Strict"
    };
    let app = Arc::new(Server {
        push: crate::push::Push::start(svc.store.clone()).ok(),
        svc,
        sessions: Default::default(),
        attempts: Default::default(),
        hashing: Semaphore::new(2),
        preview: Arc::new(Semaphore::new(1)),
        edit: Default::default(),
        cookie: cookie.into(),
    });
    Router::new()
        .route("/api/session", get(session))
        .route("/api/setup", post(setup))
        .route("/api/login", post(login))
        .route("/api/logout", post(logout))
        .route("/api/password", post(change_password))
        .route("/api/users", get(users).post(viewer))
        .route("/api/users/remove", post(remove_user))
        .route("/api/cameras", get(cameras).post(update_camera))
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
        "/archive.js" => file!("archive.js", "application/javascript"),
        "/live.js" => file!("live.js", "application/javascript"),
        "/sw.js" => file!("sw.js", "application/javascript"),
        "/style.css" => file!("style.css", "text/css"),
        "/icon.svg" => file!("icon.svg", "image/svg+xml"),
        "/manifest.webmanifest" => file!("manifest.webmanifest", "application/manifest+json"),
        _ => Code::NOT_FOUND.into_response(),
    }
}
