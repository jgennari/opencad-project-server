pub mod config;
pub mod error;
pub mod store;

use axum::{
    Json, Router,
    body::{Body, Bytes, to_bytes},
    extract::{DefaultBodyLimit, FromRequest, Path, Query, Request, State},
    http::{HeaderMap, HeaderValue, Method, StatusCode, header, uri::Authority},
    middleware::{self, Next},
    response::{IntoResponse, Redirect, Response},
    routing::{get, post},
};
use error::Error;
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{sync::Arc, time::Duration};
use store::{Condition, FILE_LIMIT, Store};
use subtle::ConstantTimeEq;
use tokio::sync::Semaphore;
use tower_http::cors::{AllowOrigin, CorsLayer};

const BODY_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Clone)]
struct App {
    store: Store,
    token_hash: Option<[u8; 32]>,
    origins: Arc<[HeaderValue]>,
    allowed_hosts: Arc<[Authority]>,
    requests: Arc<Semaphore>,
}

pub fn router(
    store: Store,
    base_path: &str,
    token: Option<&str>,
    origins: Vec<HeaderValue>,
    mut allowed_hosts: Vec<Authority>,
) -> Router {
    allowed_hosts.extend(origins.iter().filter_map(|origin| {
        let (_, host) = origin.to_str().ok()?.split_once("://")?;
        config::parse_authority(host).ok()
    }));
    let state = App {
        store,
        token_hash: token.map(|token| Sha256::digest(token).into()),
        origins: Arc::from(origins.clone()),
        allowed_hosts: Arc::from(allowed_hosts),
        requests: Arc::new(Semaphore::new(8)),
    };
    let cors = CorsLayer::new()
        .allow_origin(AllowOrigin::list(origins))
        .allow_methods([Method::GET, Method::HEAD, Method::POST, Method::PUT])
        .allow_headers([
            header::AUTHORIZATION,
            header::CONTENT_TYPE,
            header::IF_MATCH,
            header::IF_NONE_MATCH,
        ])
        .expose_headers([header::ETAG])
        .max_age(Duration::from_secs(600));

    let api = Router::new()
        .route(
            "/projects",
            get(projects)
                .post(create_project)
                .layer(DefaultBodyLimit::max(8192)),
        )
        .route("/projects/{id}/documents", get(documents))
        .route("/projects/{id}/file", get(read_file).put(write_file))
        .route("/projects/{id}/history", get(history))
        .route("/projects/{id}/restore", post(restore))
        .layer(middleware::from_fn_with_state(state.clone(), guard))
        .layer(cors)
        .layer(middleware::from_fn_with_state(state.clone(), check_host))
        .with_state(state);
    let projects = format!("{base_path}/projects");
    let projects_home = format!("{projects}/");
    Router::new()
        .nest(&format!("{base_path}/api/v1"), api)
        .route(
            &projects,
            get({
                let projects_home = projects_home.clone();
                move || async move { Redirect::permanent(&projects_home) }
            }),
        )
        .route(
            &projects_home,
            get(|| async {
                browser_asset(
                    "text/html; charset=utf-8",
                    include_str!("../web/index.html"),
                )
            }),
        )
        .route(
            &format!("{projects}/app.js"),
            get(|| async {
                browser_asset(
                    "text/javascript; charset=utf-8",
                    include_str!("../web/app.js"),
                )
            }),
        )
        .route(
            &format!("{projects}/style.css"),
            get(|| async {
                browser_asset("text/css; charset=utf-8", include_str!("../web/style.css"))
            }),
        )
}

fn browser_asset(content_type: &'static str, contents: &'static str) -> Response {
    ([
        (header::CONTENT_TYPE, content_type),
        (header::CACHE_CONTROL, "no-cache"),
        (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        (header::CONTENT_SECURITY_POLICY, "default-src 'self'; connect-src http: https:; object-src 'none'; base-uri 'none'; frame-ancestors 'none'"),
    ], contents).into_response()
}

fn request_authority(req: &Request) -> Option<Authority> {
    let authority = req.uri().authority();
    let mut values = req.headers().get_all(header::HOST).iter();
    let host = match values.next() {
        Some(value) => Some(config::parse_authority(value.to_str().ok()?).ok()?),
        None => None,
    };
    if values.next().is_some()
        || matches!((authority, &host), (Some(a), Some(h)) if !a.as_str().eq_ignore_ascii_case(h.as_str()))
    {
        return None;
    }
    authority
        .and_then(|a| config::parse_authority(a.as_str()).ok())
        .or(host)
}

async fn check_host(State(app): State<App>, req: Request, next: Next) -> Response {
    if app.token_hash.is_none() {
        let allowed = request_authority(&req).is_some_and(|authority| {
            let host = authority.host().trim_matches(['[', ']']);
            host.eq_ignore_ascii_case("localhost")
                || host
                    .parse::<std::net::IpAddr>()
                    .is_ok_and(|ip| ip.is_loopback())
                || app.allowed_hosts.iter().any(|allowed| {
                    allowed.host().eq_ignore_ascii_case(authority.host())
                        && allowed.port_u16() == authority.port_u16()
                })
        });
        if !allowed {
            return Error::new(StatusCode::FORBIDDEN, "request host not allowed").into_response();
        }
    }
    next.run(req).await
}

async fn guard(State(app): State<App>, req: Request, next: Next) -> Response {
    let mut origins = req.headers().get_all(header::ORIGIN).iter();
    if let Some(origin) = origins.next() {
        if origins.next().is_some() {
            return Error::bad("multiple browser origins").into_response();
        }
        let authority = request_authority(&req);
        let fetch_site = req.headers().get("sec-fetch-site");
        let direct = if fetch_site.is_none_or(|site| site == "same-origin") {
            authority
                .as_ref()
                .and_then(|host| config::parse_origin(&format!("http://{host}")).ok())
        } else {
            None
        };
        let proxied = if fetch_site.is_some_and(|site| site == "same-origin") {
            authority
                .as_ref()
                .and_then(|host| config::parse_origin(&format!("https://{host}")).ok())
        } else {
            None
        };
        if !app.origins.contains(origin)
            && direct.as_ref() != Some(origin)
            && proxied.as_ref() != Some(origin)
        {
            return Error::new(StatusCode::FORBIDDEN, "browser origin not allowed").into_response();
        }
    }

    if let Some(expected) = app.token_hash {
        let valid = req
            .headers()
            .get(header::AUTHORIZATION)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.split_once(' '))
            .filter(|(scheme, token)| scheme.eq_ignore_ascii_case("bearer") && token.len() <= 1024)
            .is_some_and(|(_, token)| {
                bool::from(Sha256::digest(token).as_slice().ct_eq(&expected))
            });
        if !valid {
            let mut response =
                Error::new(StatusCode::UNAUTHORIZED, "valid bearer token required").into_response();
            response
                .headers_mut()
                .insert(header::WWW_AUTHENTICATE, HeaderValue::from_static("Bearer"));
            return response;
        }
    }
    let Ok(_request) = app.requests.try_acquire() else {
        let mut response = Error::new(StatusCode::SERVICE_UNAVAILABLE, "server is busy, try again")
            .into_response();
        response
            .headers_mut()
            .insert(header::RETRY_AFTER, HeaderValue::from_static("1"));
        return response;
    };
    let mut response = next.run(req).await;
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response.headers_mut().insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    response
}

async fn storage<T: Send + 'static>(
    app: App,
    operation: impl FnOnce(Store) -> Result<T, Error> + Send + 'static,
) -> Result<T, Error> {
    tokio::task::spawn_blocking(move || operation(app.store))
        .await
        .map_err(Error::internal)?
}

async fn projects(State(app): State<App>) -> Result<Json<Value>, Error> {
    Ok(Json(
        json!({"projects": storage(app, |store| store.projects()).await?}),
    ))
}

#[derive(Deserialize)]
struct NewProject {
    name: String,
}

async fn create_project(State(app): State<App>, req: Request) -> Result<Response, Error> {
    let Json(project) =
        tokio::time::timeout(BODY_TIMEOUT, Json::<NewProject>::from_request(req, &()))
            .await
            .map_err(|_| Error::new(StatusCode::REQUEST_TIMEOUT, "request body timed out"))?
            .map_err(|error| {
                Error::new(error.status(), "expected a JSON object with a project name")
            })?;
    let project = storage(app, move |store| store.create_project(project.name)).await?;
    Ok((StatusCode::CREATED, Json(project)).into_response())
}

async fn documents(State(app): State<App>, Path(id): Path<String>) -> Result<Json<Value>, Error> {
    Ok(Json(
        json!({"documents": storage(app, move |store| store.repo(&id)?.documents()).await?}),
    ))
}

#[derive(Deserialize)]
struct FileQuery {
    path: String,
    revision: Option<String>,
    message: Option<String>,
}

#[derive(Deserialize)]
struct HistoryQuery {
    path: String,
    before: Option<String>,
}

async fn read_file(
    State(app): State<App>,
    Path(id): Path<String>,
    Query(query): Query<FileQuery>,
) -> Result<Response, Error> {
    let (bytes, version) = storage(app, move |store| {
        store
            .repo(&id)?
            .read_file(&query.path, query.revision.as_deref())
    })
    .await?;
    let mut response = bytes.into_response();
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/octet-stream"),
    );
    response.headers_mut().insert(
        header::ETAG,
        HeaderValue::from_str(&format!("\"{version}\"")).map_err(Error::internal)?,
    );
    Ok(response)
}

async fn history(
    State(app): State<App>,
    Path(id): Path<String>,
    Query(query): Query<HistoryQuery>,
) -> Result<Json<Value>, Error> {
    Ok(Json(json!({"revisions": storage(app, move |store| {
        store.repo(&id)?.history(&query.path, query.before.as_deref())
    }).await?})))
}

fn precondition(headers: &HeaderMap, allow_create: bool) -> Result<Condition, Error> {
    let mut matches = headers.get_all(header::IF_MATCH).iter();
    let mut non_matches = headers.get_all(header::IF_NONE_MATCH).iter();
    match (
        matches.next(),
        non_matches.next(),
        matches.next(),
        non_matches.next(),
    ) {
        (None, Some(value), None, None) if allow_create && value == "*" => Ok(Condition::Create),
        (Some(value), None, None, None) => {
            let version = value
                .to_str()
                .ok()
                .and_then(|tag| tag.strip_prefix('"')?.strip_suffix('"'))
                .filter(|tag| {
                    !tag.is_empty() && tag.bytes().all(|b| matches!(b, 0x21 | 0x23..=0x7e))
                })
                .ok_or_else(|| Error::bad("If-Match must contain one strong quoted version"))?;
            Ok(Condition::Match(version.into()))
        }
        (None, None, None, None) => Err(Error::new(
            StatusCode::PRECONDITION_REQUIRED,
            "a file version precondition is required",
        )),
        _ => Err(Error::bad("invalid file version precondition")),
    }
}

async fn file_body(body: Body) -> Result<Bytes, Error> {
    tokio::time::timeout(BODY_TIMEOUT, to_bytes(body, FILE_LIMIT))
        .await
        .map_err(|_| Error::new(StatusCode::REQUEST_TIMEOUT, "request body timed out"))?
        .map_err(|err| {
            if std::error::Error::source(&err)
                .is_some_and(|error| error.is::<http_body_util::LengthLimitError>())
            {
                Error::new(StatusCode::PAYLOAD_TOO_LARGE, "file exceeds size limit")
            } else {
                Error::bad("could not read upload body")
            }
        })
}

async fn write_file(
    State(app): State<App>,
    Path(id): Path<String>,
    Query(query): Query<FileQuery>,
    headers: HeaderMap,
    body: Body,
) -> Result<Json<Value>, Error> {
    if query.revision.is_some() {
        return Err(Error::bad("historical files cannot be updated directly"));
    }
    store::validate_path(&query.path)?;
    let condition = precondition(&headers, true)?;
    let bytes = file_body(body).await?;
    let version = storage(app, move |store| {
        store.repo(&id)?.write_file(
            &query.path,
            condition,
            Some(&bytes),
            None,
            query.message.as_deref(),
        )
    })
    .await?;
    Ok(Json(json!({"version": version})))
}

async fn restore(
    State(app): State<App>,
    Path(id): Path<String>,
    Query(query): Query<FileQuery>,
    headers: HeaderMap,
) -> Result<Json<Value>, Error> {
    let condition = precondition(&headers, false)?;
    let revision = query
        .revision
        .ok_or_else(|| Error::bad("revision is required"))?;
    let version = storage(app, move |store| {
        store.repo(&id)?.write_file(
            &query.path,
            condition,
            None,
            Some(&revision),
            query.message.as_deref(),
        )
    })
    .await?;
    Ok(Json(json!({"version": version})))
}
