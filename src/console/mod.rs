mod catalog;
mod charts;
mod control;
mod data;
mod keys;
mod kpi;
mod providers;
mod view;
mod wallet;

use crate::App;
use axum::{
    Form,
    extract::{FromRequest, Query, Request},
    http::{HeaderMap, StatusCode, header},
    response::{Html, IntoResponse, Redirect, Response},
};
use serde::Deserialize;
use std::{
    collections::VecDeque,
    sync::Mutex,
    time::{SystemTime, UNIX_EPOCH},
};
use subtle::ConstantTimeEq;
use uuid::Uuid;

const HISTORY_LIMIT: usize = 50_000;
const SESSION_SECONDS: u64 = 604_800; // 7 days for local operator convenience
const TICKET_SECONDS: u64 = 60;

pub(super) fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

pub(super) struct Record {
    pub at: u64,
    pub trace: Uuid,
    pub model: usize,
    pub http: u16,
    pub success: bool,
    pub ms: u64,
    pub tokens: Option<u64>,
    pub cost: Option<f64>,
    pub fallback: bool,
}

pub(super) struct Console {
    port: u16,
    cookie: String,
    sessions: Mutex<VecDeque<(Uuid, u64)>>,
    tickets: Mutex<VecDeque<(String, u64)>>,
    history: Mutex<VecDeque<Record>>,
    started: u64,
}

impl Console {
    pub fn new(port: u16) -> Self {
        Self {
            port,
            cookie: format!("remora_{port}"),
            sessions: Mutex::default(),
            tickets: Mutex::default(),
            history: Mutex::default(),
            started: now(),
        }
    }
    pub fn port(&self) -> u16 {
        self.port
    }
    pub fn issue_ticket(&self) -> (String, u64) {
        let raw = Uuid::new_v4().simple().to_string();
        let token = raw[..20].to_owned();
        let at = now();
        let mut tickets = self.tickets.lock().unwrap();
        tickets.retain(|(_, end)| *end > at);
        while tickets.len() >= 16 {
            tickets.pop_front();
        }
        tickets.push_back((token.clone(), at + TICKET_SECONDS));
        (token, TICKET_SECONDS)
    }
    fn redeem_ticket(&self, token: &str) -> bool {
        if token.len() < 16 || !token.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-') {
            return false;
        }
        let at = now();
        let mut tickets = self.tickets.lock().unwrap();
        tickets.retain(|(_, end)| *end > at);
        if let Some(pos) = tickets
            .iter()
            .position(|(key, _)| bool::from(key.as_bytes().ct_eq(token.as_bytes())))
        {
            tickets.remove(pos);
            true
        } else {
            false
        }
    }
    fn start_session(&self, current: Option<Uuid>) -> Uuid {
        let id = Uuid::new_v4();
        let mut sessions = self.sessions.lock().unwrap();
        sessions.retain(|(key, end)| Some(*key) != current && *end > now());
        if sessions.len() >= 8 {
            sessions.pop_front();
        }
        sessions.push_back((id, now() + SESSION_SECONDS));
        id
    }
    pub fn record(&self, record: Record) {
        let mut rows = self.history.lock().unwrap();
        while rows.len() >= HISTORY_LIMIT || rows.front().is_some_and(|r| r.at + 172800 < record.at)
        {
            rows.pop_front();
        }
        rows.push_back(record);
    }
    fn session(&self, headers: &HeaderMap) -> Option<Uuid> {
        let id = headers
            .get(header::COOKIE)?
            .to_str()
            .ok()?
            .split(';')
            .find_map(|pair| {
                let (name, value) = pair.trim().split_once('=')?;
                (name == self.cookie)
                    .then(|| Uuid::parse_str(value).ok())
                    .flatten()
            })?;
        self.sessions
            .lock()
            .unwrap()
            .iter()
            .any(|(key, end)| *key == id && *end > now())
            .then_some(id)
    }
    fn redirect(&self, session: Option<Uuid>) -> Response {
        self.redirect_to("/console", session)
    }
    fn redirect_to(&self, target: &str, session: Option<Uuid>) -> Response {
        let mut res = Redirect::to(target).into_response();
        let (value, age) = session
            .map(|id| (id.to_string(), SESSION_SECONDS))
            .unwrap_or_default();
        let cookie = format!(
            "{}={value}; HttpOnly; SameSite=Strict; Path=/console; Max-Age={age}",
            self.cookie
        );
        res.headers_mut()
            .insert(header::SET_COOKIE, cookie.parse().unwrap());
        res
    }
}

#[derive(Deserialize, serde::Serialize, Default, Clone)]
struct Options {
    q: Option<String>,
    vendor: Option<String>,
    buyer: Option<String>,
    product: Option<String>,
    advanced: Option<bool>,
    region: Option<String>,
    scope: Option<String>,
    tools: Option<bool>,
    streaming: Option<bool>,
    free: Option<bool>,
    window: Option<u64>,
    order: Option<String>,
    layout: Option<String>,
    page: Option<String>,
    hours: Option<u64>,
    model: Option<usize>,
    status: Option<String>,
    auto: Option<bool>,
    denied: Option<bool>,
    saved: Option<String>,
    lang: Option<String>,
    demo: Option<bool>,
}

fn resolve_lang(headers: &HeaderMap, options: &Options) -> (bool, Option<&'static str>) {
    match options
        .lang
        .as_deref()
        .map(str::trim)
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        Some("en") => return (true, Some("en")),
        Some("ko") => return (false, Some("ko")),
        _ => {}
    }
    if let Some(cookie_lang) = headers
        .get(header::COOKIE)
        .and_then(|v| v.to_str().ok())
        .and_then(|raw| {
            raw.split(';').find_map(|pair| {
                let (name, val) = pair.trim().split_once('=')?;
                (name == "remora_lang").then(|| val.trim().to_ascii_lowercase())
            })
        })
    {
        if cookie_lang == "en" {
            return (true, None);
        }
        if cookie_lang == "ko" {
            return (false, None);
        }
    }
    if let Some(accept) = headers
        .get(header::ACCEPT_LANGUAGE)
        .and_then(|v| v.to_str().ok())
    {
        let primary = accept
            .split(',')
            .next()
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase();
        if !primary.is_empty() && !primary.starts_with("ko") {
            return (true, None);
        }
    }
    (false, None)
}

#[derive(Deserialize)]
struct TicketQuery {
    t: String,
    page: Option<String>,
}

#[derive(Deserialize)]
struct Login {
    token: String,
}

async fn dispatch(app: &App, req: Request) -> Response {
    let console = &app.console;
    let session = console.session(req.headers());
    let path = req.uri().path();
    if req.method() == "POST" {
        // The outer handler verifies an exact same-origin match before we read credentials.
        if !req.headers().contains_key(header::ORIGIN) {
            return StatusCode::FORBIDDEN.into_response();
        }
        if path == "/console/wallet" {
            if session.is_none() || app.serving || !app.store.prepaid {
                return StatusCode::FORBIDDEN.into_response();
            }
            let Ok(Form(input)) = Form::<wallet::Input>::from_request(req, &()).await else {
                return StatusCode::BAD_REQUEST.into_response();
            };
            if let Err((status, code)) = wallet::submit(app, input) {
                let message = match code {
                    "insufficient_credit" => "사용 가능 잔액이 부족합니다.",
                    "pending_order_limit" => {
                        "승인 대기 주문이 20건입니다. 먼저 대기 주문을 처리하세요."
                    }
                    "state_unavailable" => "결제 내역을 확인할 수 없습니다.",
                    _ => "주문 상태와 금액을 다시 확인하세요.",
                };
                return (StatusCode::from_u16(status).unwrap(),Html(format!(r#"<meta charset="utf-8"><p>{message}</p><a href="/console?page=usage#wallet">지갑으로 돌아가기</a>"#))).into_response();
            }
            return Redirect::to("/console?page=usage#wallet").into_response();
        }
        if path == "/console/benchmark" {
            if session.is_none() || app.serving {
                return StatusCode::FORBIDDEN.into_response();
            }
            let Ok(mut slot) = app.benchmark.try_lock() else {
                return StatusCode::CONFLICT.into_response();
            };
            if slot
                .as_ref()
                .is_some_and(|last| now().saturating_sub(last.at) < 60)
            {
                return StatusCode::TOO_MANY_REQUESTS.into_response();
            }
            let smoke = crate::bench::Options {
                requests: 400,
                rps: 200,
                concurrency: 8,
            };
            let Ok(report) = crate::bench::run(smoke).await else {
                return StatusCode::SERVICE_UNAVAILABLE.into_response();
            };
            *slot = Some(report);
            return Redirect::to("/console?page=kpi#benchmark").into_response();
        }
        if path == "/console/rules" || path == "/console" {
            if session.is_none() || app.serving {
                return StatusCode::FORBIDDEN.into_response();
            }
            let (en, _) = resolve_lang(req.headers(), &Options::default());
            let Ok(Form(input)) = Form::<control::Editor>::from_request(req, &()).await else {
                return StatusCode::BAD_REQUEST.into_response();
            };
            let panel = control::editor(app, &Options::default(), Some(input));
            let dashboard = data::Dashboard::live(app, 24, false).await;
            let options = Options {
                page: Some("routes".into()),
                ..Default::default()
            };
            return Html(view::render(&dashboard, &options, true, false, &panel, en))
                .into_response();
        }
        if path == "/console/providers" {
            if session.is_none() || app.serving {
                return StatusCode::FORBIDDEN.into_response();
            }
            let Ok(Form(input)) = Form::<providers::ProviderForm>::from_request(req, &()).await
            else {
                return StatusCode::BAD_REQUEST.into_response();
            };
            return match providers::submit(app, input) {
                Ok(tag) => Redirect::to(&format!("/console?page=connect&saved={tag}")).into_response(),
                Err((status, code)) => (
                    StatusCode::from_u16(status).unwrap(),
                    Html(format!(
                        r#"<meta charset="utf-8"><p>{}</p><a href="/console?page=connect">연결 설정으로 돌아가기</a>"#,
                        providers::error_message(code)
                    )),
                )
                    .into_response(),
            };
        }
        if path == "/console/keys/create" {
            if session.is_none() || app.serving {
                return StatusCode::FORBIDDEN.into_response();
            }
            let (en, _) = resolve_lang(req.headers(), &Options::default());
            let Ok(Form(input)) = Form::<keys::CreateForm>::from_request(req, &()).await else {
                return StatusCode::BAD_REQUEST.into_response();
            };
            let (issued, err) = match keys::create_key(app, input) {
                Ok(secret) => (Some(secret), None),
                Err(code) => (None, Some(code)),
            };
            let panel = keys::render(app, issued.as_deref(), err, en);
            let dashboard = data::Dashboard::live(app, 24, false).await;
            let options = Options {
                page: Some("keys".into()),
                ..Default::default()
            };
            return Html(view::render(&dashboard, &options, true, false, &panel, en))
                .into_response();
        }
        if path == "/console/keys/revoke" {
            if session.is_none() || app.serving {
                return StatusCode::FORBIDDEN.into_response();
            }
            let Ok(Form(input)) = Form::<keys::RevokeForm>::from_request(req, &()).await else {
                return StatusCode::BAD_REQUEST.into_response();
            };
            let key_id = input.id.trim().to_owned();
            if keys::revoke_key(app, input).is_ok() {
                app.store
                    .record_audit("console", "api_key.revoke", &key_id, "");
            }
            return Redirect::to("/console?page=keys").into_response();
        }
        if path == "/console/logout" {
            console
                .sessions
                .lock()
                .unwrap()
                .retain(|(id, _)| Some(*id) != session);
            return console.redirect(None);
        }
        if path != "/console/login" {
            return StatusCode::NOT_FOUND.into_response();
        }
        let Ok(Form(input)) = Form::<Login>::from_request(req, &()).await else {
            return StatusCode::BAD_REQUEST.into_response();
        };
        if !bool::from(
            format!("Bearer {}", input.token)
                .as_bytes()
                .ct_eq(app.auth.as_bytes()),
        ) {
            return Redirect::to("/console?page=connect&denied=true").into_response();
        }
        let id = console.start_session(session);
        return console.redirect(Some(id));
    }
    if req.method() != "GET" {
        return StatusCode::METHOD_NOT_ALLOWED.into_response();
    }
    let asset = |mime: &'static str, bytes: &'static [u8]| {
        ([(header::CONTENT_TYPE, mime)], bytes).into_response()
    };
    match path {
        "/" => return Redirect::to("/console").into_response(),
        "/console/style.css" => {
            return asset("text/css; charset=utf-8", include_bytes!("style.css"));
        }
        "/console/app.js" => {
            return asset(
                "application/javascript; charset=utf-8",
                b"document.querySelectorAll('.copy-btn').forEach(function(b){b.addEventListener('click',function(){if(!navigator.clipboard)return;navigator.clipboard.writeText(b.dataset.copy||'').then(function(){var t=b.textContent;b.textContent=b.dataset.done||'Copied';setTimeout(function(){b.textContent=t;},1500);});});});",
            );
        }
        "/console/regular.woff2" => {
            return asset("font/woff2", include_bytes!("pretendard-regular.woff2"));
        }
        "/console/bold.woff2" => {
            return asset("font/woff2", include_bytes!("pretendard-bold.woff2"));
        }
        "/console/font-license" => {
            return asset(
                "text/plain; charset=utf-8",
                include_bytes!("pretendard-OFL.txt"),
            );
        }
        "/console/ticket" => {
            let Ok(Query(query)) = Query::<TicketQuery>::try_from_uri(req.uri()) else {
                return Redirect::to("/console?page=connect&denied=true").into_response();
            };
            if !console.redeem_ticket(query.t.trim()) {
                return Redirect::to("/console?page=connect&denied=true").into_response();
            }
            let page = query
                .page
                .as_deref()
                .filter(|p| {
                    matches!(
                        *p,
                        "connect"
                            | "overview"
                            | "routes"
                            | "models"
                            | "kpi"
                            | "usage"
                            | "keys"
                            | "requests"
                            | "guide"
                    )
                })
                .unwrap_or("connect");
            let id = console.start_session(session);
            return console.redirect_to(&format!("/console?page={page}"), Some(id));
        }
        path if path.starts_with("/console/t/") => {
            let token = path.trim_start_matches("/console/t/");
            if !console.redeem_ticket(token) {
                return Redirect::to("/console?page=connect&denied=true").into_response();
            }
            let id = console.start_session(session);
            return console.redirect_to("/console?page=connect", Some(id));
        }
        "/console" => {}
        _ => return StatusCode::NOT_FOUND.into_response(),
    }
    let Ok(Query(options)) = Query::<Options>::try_from_uri(req.uri()) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let (en, set_lang_cookie) = resolve_lang(req.headers(), &options);
    let hours = options
        .hours
        .filter(|h| matches!(h, 1 | 6 | 24))
        .unwrap_or(24);
    let live = session.is_some();
    let demo_preview = !live && options.demo == Some(true);
    let effective_options = if !live && !demo_preview && options.page.as_deref() != Some("guide") {
        Options {
            page: Some("connect".into()),
            ..options.clone()
        }
    } else {
        options.clone()
    };
    let routes = effective_options.page.as_deref() == Some("routes");
    let kpi_page = effective_options.page.as_deref() == Some("kpi");
    let dashboard = if live {
        data::Dashboard::live(app, hours, !routes && !kpi_page).await
    } else {
        data::Dashboard::demo(hours)
    };
    let panel = if kpi_page {
        kpi::render(app, live, hours)
    } else if live && !app.serving && routes {
        control::editor(app, &effective_options, None)
    } else if live && !app.serving && effective_options.page.as_deref() == Some("connect") {
        providers::render(app, effective_options.saved.as_deref(), en)
    } else if live && !app.serving && effective_options.page.as_deref() == Some("keys") {
        keys::render(app, None, None, en)
    } else if live && !app.serving && effective_options.page.as_deref() == Some("usage") {
        let mut panel = if app.store.prepaid {
            wallet::render(app).unwrap_or_else(|_| {
                if en {
                    "<p class=warn>Unable to load wallet.</p>".into()
                } else {
                    "<p class=warn>지갑을 조회할 수 없습니다.</p>".into()
                }
            })
        } else {
            String::new()
        };
        panel.push_str(&control::ledger(app));
        panel
    } else {
        String::new()
    };
    let mut page = Html(view::render(
        &dashboard,
        &effective_options,
        live,
        app.serving,
        &panel,
        en,
    ))
    .into_response();
    if let Some(val) = set_lang_cookie {
        let cookie = format!("remora_lang={val}; SameSite=Lax; Path=/console; Max-Age=31536000");
        page.headers_mut()
            .append(header::SET_COOKIE, cookie.parse().unwrap());
    }
    if options.auto == Some(true) && options.page.as_deref() != Some("connect") {
        page.headers_mut().insert("refresh", "15".parse().unwrap());
    }
    page
}

pub(super) async fn handle(app: &App, req: Request) -> Response {
    let mut res = dispatch(app, req).await;
    let h = res.headers_mut();
    h.insert(header::CACHE_CONTROL, "no-store".parse().unwrap());
    h.insert("referrer-policy", "same-origin".parse().unwrap());
    h.insert("x-content-type-options", "nosniff".parse().unwrap());
    h.insert("content-security-policy",
        "default-src 'none'; script-src 'self'; style-src 'self'; font-src 'self'; img-src 'self'; form-action 'self'; base-uri 'none'; frame-ancestors 'none'".parse().unwrap());
    res
}
