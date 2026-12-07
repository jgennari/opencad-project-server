use axum::{
    Router,
    body::{Body, to_bytes},
    http::{Request, StatusCode},
};
use opencad_project_server::{
    config::parse_origin,
    router,
    store::{FILE_LIMIT, Store},
};
use serde_json::{Value, json};
use tempfile::TempDir;
use tower::ServiceExt;

fn app(dir: &TempDir, base: &str, token: Option<&str>) -> Router {
    router(
        Store::open(dir.path()).unwrap(),
        base,
        token,
        vec![],
        vec![],
    )
}

fn request(method: &'static str, uri: &str, body: impl Into<Body>) -> Request<Body> {
    Request::builder()
        .method(method)
        .uri(uri)
        .header("host", "localhost:8080")
        .body(body.into())
        .unwrap()
}

async fn send(app: &Router, req: Request<Body>) -> (StatusCode, axum::http::HeaderMap, Vec<u8>) {
    let response = app.clone().oneshot(req).await.unwrap();
    let (parts, body) = response.into_parts();
    (
        parts.status,
        parts.headers,
        to_bytes(body, FILE_LIMIT).await.unwrap().to_vec(),
    )
}

fn json_body(body: Vec<u8>) -> Value {
    serde_json::from_slice(&body).unwrap()
}

fn with(mut req: Request<Body>, name: &'static str, value: &str) -> Request<Body> {
    req.headers_mut().insert(name, value.parse().unwrap());
    req
}

async fn project(app: &Router) -> String {
    let req = with(
        request("POST", "/api/v1/projects", r#"{"name":"Workshop"}"#),
        "content-type",
        "application/json",
    );
    let (status, _, body) = send(app, req).await;
    assert_eq!(
        status,
        StatusCode::CREATED,
        "{}",
        String::from_utf8_lossy(&body)
    );
    let body = json_body(body);
    assert_eq!(body["name"], "Workshop");
    body["id"].as_str().unwrap().into()
}

async fn save(
    app: &Router,
    uri: &str,
    body: impl Into<Body>,
    condition: (&'static str, &str),
) -> String {
    let (status, _, body) = send(
        app,
        with(request("PUT", uri, body), condition.0, condition.1),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
    json_body(body)["version"].as_str().unwrap().into()
}

fn quote(value: &str) -> String {
    format!("\"{value}\"")
}

#[tokio::test]
async fn roundtrip_history_and_aba_restore_with_named_revisions() {
    let dir = TempDir::new().unwrap();
    let service = app(&dir, "", None);
    let id = project(&service).await;
    let root = format!("/api/v1/projects/{id}");
    let file = format!("{root}/file?path=parts%2Fbolt%20%2B%3A%C3%A9.step");
    let history = format!("{root}/history?path=parts%2Fbolt%20%2B%3A%C3%A9.step");
    let a = save(
        &service,
        &format!("{file}&message=First%20draft"),
        vec![0, 255, 1],
        ("if-none-match", "*"),
    )
    .await;
    let b = save(&service, &file, "B", ("if-match", &quote(&a))).await;
    let other_path = format!("{root}/file?path=other.txt");
    let other = save(&service, &other_path, "", ("if-none-match", "*")).await;
    let (status, headers, bytes) = send(&service, request("GET", &file, "")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers["etag"], quote(&b));
    assert_eq!(bytes, b"B");

    let (_, headers, bytes) = send(
        &service,
        request("GET", &format!("{file}&revision={a}"), ""),
    )
    .await;
    assert_eq!(headers["etag"], quote(&a));
    assert_eq!(bytes, [0, 255, 1]);
    assert_eq!(
        send(
            &service,
            request("GET", &format!("{file}&revision={other}"), "")
        )
        .await
        .0,
        StatusCode::NOT_FOUND
    );

    let restore = format!(
        "{root}/restore?path=parts%2Fbolt%20%2B%3A%C3%A9.step&revision={a}&message=Milestone%20A"
    );
    let (status, _, body) = send(
        &service,
        with(request("POST", &restore, ""), "if-match", &quote(&b)),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
    let c = json_body(body)["version"].as_str().unwrap().to_owned();
    assert_ne!(c, a);
    assert_ne!(c, b);
    let (_, headers, bytes) = send(&service, request("GET", &file, "")).await;
    assert_eq!(headers["etag"], quote(&c));
    assert_eq!(bytes, [0, 255, 1]);
    for (method, target, h, val) in [
        ("PUT", file.as_str(), "if-match", quote(&a)),
        ("POST", restore.as_str(), "if-match", quote(&a)),
        ("PUT", file.as_str(), "if-none-match", "*".into()),
    ] {
        assert_eq!(
            send(&service, with(request(method, target, "stale"), h, &val))
                .await
                .0,
            StatusCode::PRECONDITION_FAILED
        );
    }
    let d = save(
        &service,
        &format!("{file}&message=Named%20unchanged"),
        vec![0, 255, 1],
        ("if-match", &quote(&c)),
    )
    .await;
    let revisions = json_body(send(&service, request("GET", &history, "")).await.2)["revisions"]
        .as_array()
        .unwrap()
        .clone();
    assert_eq!(revisions.len(), 4);
    assert_eq!(revisions[0]["id"], d);
    assert_eq!(revisions[0]["message"], "Named unchanged");
    assert_eq!(revisions[1]["id"], c);
    assert_eq!(revisions[1]["message"], "Milestone A");
    assert_eq!(revisions[2]["id"], b);
    assert_eq!(revisions[2]["message"], "Save file");
    assert_eq!(revisions[3]["id"], a);
    assert_eq!(revisions[3]["message"], "First draft");
    assert!(revisions[0]["created"].as_str().unwrap().contains('T'));
    let remaining = json_body(
        send(
            &service,
            request("GET", &format!("{history}&before={b}"), ""),
        )
        .await
        .2,
    );
    assert_eq!(remaining["revisions"].as_array().unwrap().len(), 1);
    assert_eq!(remaining["revisions"][0]["id"], a);

    let reopened = app(&dir, "", None);
    let projects = json_body(
        send(&reopened, request("GET", "/api/v1/projects", ""))
            .await
            .2,
    );
    assert_eq!(projects, json!({"projects":[{"id":id,"name":"Workshop"}]}));
    let documents = json_body(
        send(&reopened, request("GET", &format!("{root}/documents"), ""))
            .await
            .2,
    );
    assert_eq!(
        documents,
        json!({"documents":[{"path":"other.txt","version":other},{"path":"parts/bolt +:é.step","version":d}]})
    );
}

#[tokio::test]
async fn commit_subject_cannot_spoof_another_file_marker() {
    let dir = TempDir::new().unwrap();
    let service = app(&dir, "", None);
    let id = project(&service).await;
    let root = format!("/api/v1/projects/{id}");
    let a = save(
        &service,
        &format!("{root}/file?path=a"),
        "a",
        ("if-none-match", "*"),
    )
    .await;
    let b = save(
        &service,
        &format!("{root}/file?path=b&message=Project-Path%3A%20%5B61%5D"),
        "b",
        ("if-none-match", "*"),
    )
    .await;
    for (file, id) in [("a", a), ("b", b)] {
        let (_, headers, bytes) = send(
            &service,
            request("GET", &format!("{root}/file?path={file}"), ""),
        )
        .await;
        assert_eq!(headers["etag"], quote(&id));
        assert_eq!(bytes, file.as_bytes());
        let history = json_body(
            send(
                &service,
                request("GET", &format!("{root}/history?path={file}"), ""),
            )
            .await
            .2,
        );
        assert_eq!(history["revisions"].as_array().unwrap().len(), 1);
        assert_eq!(history["revisions"][0]["id"], id);
    }
}

#[tokio::test]
async fn concurrent_saves_are_atomic_across_independent_stores() {
    let dir = TempDir::new().unwrap();
    let left = app(&dir, "", None);
    let right = app(&dir, "", None);
    let id = project(&left).await;
    let base = format!("/api/v1/projects/{id}");
    let file = format!("{base}/file?path=x");
    let version = save(&left, &file, "start", ("if-none-match", "*")).await;
    let put = |data| with(request("PUT", &file, data), "if-match", &quote(&version));
    let (a, b) = tokio::join!(send(&left, put("left")), send(&right, put("right")));
    assert!(matches!(
        (a.0, b.0),
        (StatusCode::OK, StatusCode::PRECONDITION_FAILED)
            | (StatusCode::PRECONDITION_FAILED, StatusCode::OK)
    ));
    let other_a = format!("{base}/file?path=a");
    let other_b = format!("{base}/file?path=b");
    let (a, b) = tokio::join!(
        save(&left, &other_a, "a", ("if-none-match", "*")),
        save(&right, &other_b, "b", ("if-none-match", "*")),
    );
    let docs = json_body(
        send(&left, request("GET", &format!("{base}/documents"), ""))
            .await
            .2,
    );
    assert_eq!(docs["documents"].as_array().unwrap().len(), 3);
    assert_eq!(docs["documents"][0]["version"], a);
    assert_eq!(docs["documents"][1]["version"], b);
    let output = std::process::Command::new("git")
        .arg("--git-dir")
        .arg(dir.path().join(&id))
        .args(["rev-list", "--parents", "main"])
        .output()
        .unwrap();
    assert!(output.status.success());
    let lines = String::from_utf8(output.stdout).unwrap();
    assert_eq!(
        lines
            .lines()
            .map(|line| line.split_whitespace().count())
            .collect::<Vec<_>>(),
        [2, 2, 2, 1]
    );
}

#[tokio::test]
async fn validation_and_limits_do_not_write() {
    let dir = TempDir::new().unwrap();
    let service = app(&dir, "", None);
    let id = project(&service).await;
    let root = format!("/api/v1/projects/{id}");
    for suffix in [
        "path=%2Fabsolute",
        "path=parent%2F..%2Fsecret",
        "path=%2Egit%2Fconfig",
        "path=bad%00name",
        "path=back%5Cslash",
        "path=file&message=line%0Aline",
        "path=file&message=%E2%80%A8line",
        "path=file&message=",
    ] {
        let req = with(
            request("PUT", &format!("{root}/file?{suffix}"), "bad"),
            "if-none-match",
            "*",
        );
        assert_eq!(
            send(&service, req).await.0,
            StatusCode::BAD_REQUEST,
            "{suffix}"
        );
    }
    let file = format!("{root}/file?path=file");
    assert_eq!(
        send(&service, request("PUT", &file, "bad")).await.0,
        StatusCode::PRECONDITION_REQUIRED
    );
    let oversize = with(
        request("PUT", &file, vec![0; FILE_LIMIT + 1]),
        "if-none-match",
        "*",
    );
    assert_eq!(
        send(&service, oversize).await.0,
        StatusCode::PAYLOAD_TOO_LARGE
    );
    assert_eq!(
        json_body(
            send(&service, request("GET", &format!("{root}/documents"), ""))
                .await
                .2
        ),
        json!({"documents":[]})
    );
    save(&service, &file, "", ("if-none-match", "*")).await;
    let nested = format!("{root}/file?path=file%2Fnested");
    assert_eq!(
        send(
            &service,
            with(request("PUT", &nested, ""), "if-none-match", "*")
        )
        .await
        .0,
        StatusCode::CONFLICT
    );
    assert_eq!(
        send(
            &service,
            with(request("PUT", &file, ""), "if-match", "W/\"weak\"")
        )
        .await
        .0,
        StatusCode::BAD_REQUEST
    );
}

#[tokio::test]
async fn tokenless_host_guard_rejects_rebinding_and_accepts_configured_proxy() {
    let dir = TempDir::new().unwrap();
    let default = app(&dir, "", None);
    for origin in [None, Some("http://rebound.example:8080")] {
        let mut req = with(
            request("GET", "/api/v1/projects", ""),
            "host",
            "rebound.example:8080",
        );
        if let Some(origin) = origin {
            req = with(req, "origin", origin);
        }
        assert_eq!(send(&default, req).await.0, StatusCode::FORBIDDEN);
    }
    for host in ["localhost:8080", "127.0.0.1:8080", "[::1]:8080"] {
        assert_eq!(
            send(
                &default,
                with(request("GET", "/api/v1/projects", ""), "host", host)
            )
            .await
            .0,
            StatusCode::OK
        );
    }
    let proxy = router(
        Store::open(dir.path()).unwrap(),
        "/cad",
        None,
        vec![parse_origin("https://ui.example").unwrap()],
        vec!["cad.example:8443".parse().unwrap()],
    );
    let endpoint = "/cad/api/v1/projects";
    let req = with(request("GET", endpoint, ""), "host", "cad.example:8443");
    let req = with(
        with(req, "origin", "https://cad.example:8443"),
        "sec-fetch-site",
        "same-origin",
    );
    assert_eq!(send(&proxy, req).await.0, StatusCode::OK);
    let req = with(
        with(request("GET", endpoint, ""), "host", "cad.example:8443"),
        "origin",
        "https://ui.example",
    );
    let (status, headers, _) = send(&proxy, req).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers["access-control-allow-origin"], "https://ui.example");
    let req = with(request("GET", endpoint, ""), "host", "cad.example");
    assert_eq!(send(&proxy, req).await.0, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn authenticated_cors_preflight_and_prefix() {
    let dir = TempDir::new().unwrap();
    let service = router(
        Store::open(dir.path()).unwrap(),
        "/cad",
        Some("secret"),
        vec![parse_origin("https://ui.example").unwrap()],
        vec![],
    );
    let endpoint = "/cad/api/v1/projects";
    let req = with(request("GET", endpoint, ""), "host", "cad.example");
    assert_eq!(send(&service, req).await.0, StatusCode::UNAUTHORIZED);
    let req = with(
        with(request("GET", endpoint, ""), "host", "cad.example"),
        "authorization",
        "Bearer secret",
    );
    assert_eq!(send(&service, req).await.0, StatusCode::OK);
    let req = with(
        request("OPTIONS", endpoint, ""),
        "origin",
        "https://ui.example",
    );
    let req = with(
        with(req, "access-control-request-method", "PUT"),
        "access-control-request-headers",
        "authorization, if-match",
    );
    let (status, headers, _) = send(&service, req).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers["access-control-allow-origin"], "https://ui.example");
    assert!(
        headers["access-control-allow-headers"]
            .to_str()
            .unwrap()
            .contains("authorization")
    );
    let req = with(
        with(
            request("GET", endpoint, ""),
            "authorization",
            "Bearer secret",
        ),
        "origin",
        "https://ui.example",
    );
    let (status, headers, _) = send(&service, req).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers["access-control-expose-headers"], "etag");
    let req = with(
        with(
            request("GET", endpoint, ""),
            "authorization",
            "Bearer secret",
        ),
        "origin",
        "https://bad.example",
    );
    assert_eq!(send(&service, req).await.0, StatusCode::FORBIDDEN);
    let (status, _, page) = send(
        &service,
        request("GET", "/cad/projects/?project=demo&path=a", ""),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(String::from_utf8(page).unwrap().contains("app.js"));
    assert_eq!(
        send(&service, request("GET", "/api/v1/projects", ""))
            .await
            .0,
        StatusCode::NOT_FOUND
    );
}
