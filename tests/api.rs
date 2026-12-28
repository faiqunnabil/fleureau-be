#![allow(clippy::unwrap_used)]

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use fleureau_be::{api::App, store::Store};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};
use tower::ServiceExt;

const NOW: i64 = 1_798_300_000;

struct Server {
    router: Router,
    clock: Arc<AtomicI64>,
}

impl Server {
    fn new() -> Self {
        let clock = Arc::new(AtomicI64::new(NOW));
        let hands = Arc::clone(&clock);
        let store = Store::in_memory().unwrap();
        let app = App::new(store, None, Arc::new(move || hands.load(Ordering::SeqCst)));
        Self {
            router: app.router(),
            clock,
        }
    }

    fn pass(&self, seconds: i64) {
        self.clock.fetch_add(seconds, Ordering::SeqCst);
    }

    async fn call(
        &self,
        method: &str,
        path: &str,
        token: &str,
        body: Value,
    ) -> (StatusCode, Value) {
        let request = Request::builder()
            .method(method)
            .uri(path)
            .header(header::AUTHORIZATION, format!("Bearer {token}"))
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(body.to_string()))
            .unwrap();
        let response = self.router.clone().oneshot(request).await.unwrap();
        let status = response.status();
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        (
            status,
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        )
    }

    async fn post(&self, path: &str, token: &str, body: Value) -> (StatusCode, Value) {
        self.call("POST", path, token, body).await
    }

    async fn device(&self) -> String {
        let (status, body) = self.post("/v1/devices", "", json!({})).await;
        assert_eq!(status, StatusCode::CREATED);
        body["token"].as_str().unwrap().to_owned()
    }

    async fn register(&self, address: &str) -> StatusCode {
        let request = Request::post("/v1/devices")
            .header("x-real-ip", address)
            .body(Body::empty())
            .unwrap();
        let response = self.router.clone().oneshot(request).await.unwrap();
        response.status()
    }

    async fn code(&self, token: &str) -> String {
        let (status, body) = self.post("/v1/invites", token, json!({})).await;
        assert_eq!(status, StatusCode::CREATED);
        body["code"].as_str().unwrap().to_owned()
    }

    async fn join(&self, token: &str, code: &str) -> StatusCode {
        self.post("/v1/couple", token, json!({ "code": code }))
            .await
            .0
    }

    async fn couple(&self) -> (String, String) {
        let (ana, ben) = (self.device().await, self.device().await);
        let code = self.code(&ana).await;
        assert_eq!(self.join(&ben, &code).await, StatusCode::NO_CONTENT);
        (ana, ben)
    }

    async fn sync(&self, token: &str, change: Value) -> Value {
        let (status, body) = self.post("/v1/sync", token, request(change)).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        body
    }
}

fn request(change: Value) -> Value {
    let mut body = json!({ "status": {
        "name": "Ana", "animal": "CALICO/CLASSIC", "drunk_ml": 700, "target_ml": 2000,
        "streak": 3, "last_drink_at": NOW, "day_ends_at": NOW + 3600
    }});
    for (key, value) in change.as_object().unwrap() {
        body[key] = value.clone();
    }
    body
}

fn plot(cell: u16, item: Value, mine: bool) -> Value {
    json!({ "month": "2026-12", "cell": cell, "item": item, "fullness": 1, "mine": mine })
}

#[tokio::test]
async fn a_code_pairs_two_phones_once() {
    let server = Server::new();
    let (ana, ben, eve) = (
        server.device().await,
        server.device().await,
        server.device().await,
    );
    let code = server.code(&ana).await;
    assert_eq!(code.len(), 6);
    assert_eq!(server.join(&ana, &code).await, StatusCode::NOT_FOUND);
    let typed = format!(" {} ", code.to_lowercase());
    assert_eq!(server.join(&ben, &typed).await, StatusCode::NO_CONTENT);
    assert_eq!(server.join(&eve, &code).await, StatusCode::NOT_FOUND);
    assert_eq!(server.join(&ben, &code).await, StatusCode::CONFLICT);
    let (status, _) = server.post("/v1/invites", &ana, json!({})).await;
    assert_eq!(status, StatusCode::CONFLICT);
}

#[tokio::test]
async fn a_code_works_for_ten_minutes() {
    let server = Server::new();
    let (ana, ben) = (server.device().await, server.device().await);
    let code = server.code(&ana).await;
    server.pass(10 * 60);
    assert_eq!(server.join(&ben, &code).await, StatusCode::NOT_FOUND);
    let code = server.code(&ana).await;
    server.pass(10 * 60 - 1);
    assert_eq!(server.join(&ben, &code).await, StatusCode::NO_CONTENT);
}

#[tokio::test]
async fn guessing_codes_is_slowed_down() {
    let server = Server::new();
    let (ana, ben) = (server.device().await, server.device().await);
    for _ in 0..10 {
        assert_eq!(server.join(&ben, "AAAAAA").await, StatusCode::NOT_FOUND);
    }
    assert_eq!(
        server.join(&ben, "AAAAAA").await,
        StatusCode::TOO_MANY_REQUESTS
    );
    assert_eq!(server.join(&ana, "AAAAAA").await, StatusCode::NOT_FOUND);
    server.pass(60);
    assert_eq!(server.join(&ben, "AAAAAA").await, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn one_address_cannot_block_the_others() {
    let server = Server::new();
    let register = async |address: &str| server.register(address).await;
    for _ in 0..50 {
        assert_eq!(register("192.0.2.1").await, StatusCode::CREATED);
    }
    assert_eq!(register("192.0.2.1").await, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(
        register("::ffff:192.0.2.1").await,
        StatusCode::TOO_MANY_REQUESTS
    );
    assert_eq!(register("192.0.2.2").await, StatusCode::CREATED);
    for last in 0..50 {
        assert_eq!(
            register(&format!("2001:db8::{last}")).await,
            StatusCode::CREATED
        );
    }
    assert_eq!(
        register("2001:db8::ffff").await,
        StatusCode::TOO_MANY_REQUESTS
    );
    assert_eq!(register("2001:db8:0:1::1").await, StatusCode::CREATED);
}

#[tokio::test]
async fn only_known_tokens_get_in() {
    let server = Server::new();
    for (method, path) in [
        ("POST", "/v1/invites"),
        ("POST", "/v1/couple"),
        ("POST", "/v1/sync"),
        ("POST", "/v1/pokes"),
        ("DELETE", "/v1/device"),
    ] {
        let (status, _) = server.call(method, path, "nope", request(json!({}))).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{method} {path}");
    }
}

#[tokio::test]
async fn partners_see_each_others_day_and_nobody_else_does() {
    let server = Server::new();
    let (ana, ben) = server.couple().await;
    let eve = server.device().await;
    let first = server.sync(&ana, json!({})).await;
    assert!(first["couple"].is_i64());
    assert_eq!(first["partner"], Value::Null);
    let seen = server.sync(&ben, json!({})).await;
    assert_eq!(seen["partner"]["name"], "Ana");
    assert_eq!(seen["partner"]["drunk_ml"], 700);
    let outside = server
        .sync(&eve, json!({ "couple": first["couple"] }))
        .await;
    assert_eq!(outside["couple"], Value::Null);
    assert_eq!(outside["partner"], Value::Null);
}

#[tokio::test]
async fn the_garden_is_shared_and_knows_who_planted() {
    let server = Server::new();
    let (ana, ben) = server.couple().await;
    let couple = server.sync(&ana, json!({})).await["couple"].clone();
    let planted = json!({ "couple": couple, "plots": [plot(4, json!("IRIS"), true)] });
    let own = server.sync(&ana, planted).await;
    assert_eq!(own["plots"], json!([plot(4, json!("IRIS"), true)]));
    let seen = server.sync(&ben, json!({ "couple": couple })).await;
    assert_eq!(seen["plots"], json!([plot(4, json!("IRIS"), false)]));

    let removed =
        json!({ "couple": couple, "since": seen["rev"], "plots": [plot(4, Value::Null, true)] });
    server.sync(&ben, removed).await;
    let news = server
        .sync(&ana, json!({ "couple": couple, "since": own["rev"] }))
        .await;
    assert_eq!(news["plots"], json!([plot(4, Value::Null, false)]));
    let nothing = server
        .sync(&ana, json!({ "couple": couple, "since": news["rev"] }))
        .await;
    assert_eq!(nothing["plots"], json!([]));

    let undone = json!({ "couple": couple, "plots": [plot(4, json!("IRIS"), false)] });
    server.sync(&ben, undone).await;
    let back = server
        .sync(&ana, json!({ "couple": couple, "since": news["rev"] }))
        .await;
    assert_eq!(back["plots"], json!([plot(4, json!("IRIS"), true)]));
}

#[tokio::test]
async fn merging_keeps_what_already_stands() {
    let server = Server::new();
    let (ana, ben) = server.couple().await;
    let couple = server.sync(&ana, json!({})).await["couple"].clone();
    let garden = |plots: Value| json!({ "couple": couple, "merge": true, "plots": plots });
    server
        .sync(&ana, garden(json!([plot(1, json!("IRIS"), true)])))
        .await;
    let both = json!([plot(1, json!("DAISY"), true), plot(2, json!("PINE"), true)]);
    let merged = server.sync(&ben, garden(both)).await;
    assert_eq!(
        merged["plots"],
        json!([plot(1, json!("IRIS"), false), plot(2, json!("PINE"), true)])
    );
}

#[tokio::test]
async fn plots_for_another_couple_are_ignored() {
    let server = Server::new();
    let (ana, _) = server.couple().await;
    let stale = json!({ "couple": 999, "since": 50, "plots": [plot(1, json!("IRIS"), true)] });
    assert_eq!(server.sync(&ana, stale).await["plots"], json!([]));
}

#[tokio::test]
async fn a_poke_needs_a_partner_and_half_an_hour() {
    let server = Server::new();
    let single = server.device().await;
    let (status, _) = server.post("/v1/pokes", &single, json!({})).await;
    assert_eq!(status, StatusCode::CONFLICT);

    let (ana, ben) = server.couple().await;
    let poke = async |token: &str| server.post("/v1/pokes", token, json!({})).await;
    assert_eq!(poke(&ana).await.0, StatusCode::NO_CONTENT);
    server.pass(60);
    let (status, body) = poke(&ana).await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(body["wait_seconds"], 29 * 60);
    assert_eq!(poke(&ben).await.0, StatusCode::NO_CONTENT);

    server.sync(&ana, json!({})).await;
    let seen = server.sync(&ben, json!({})).await;
    assert_eq!(seen["poked_at"], NOW);
    assert_eq!(seen["poke_wait_seconds"], 30 * 60);
    server.pass(29 * 60);
    assert_eq!(poke(&ana).await.0, StatusCode::NO_CONTENT);
}

#[tokio::test]
async fn leaving_deletes_everything_shared() {
    let server = Server::new();
    let (ana, ben) = server.couple().await;
    let couple = server.sync(&ana, json!({})).await["couple"].clone();
    server
        .sync(
            &ana,
            json!({ "couple": couple, "plots": [plot(1, json!("IRIS"), true)] }),
        )
        .await;
    let (status, _) = server.call("DELETE", "/v1/device", &ana, json!({})).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, _) = server.post("/v1/sync", &ana, request(json!({}))).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let alone = server.sync(&ben, json!({ "couple": couple })).await;
    assert_eq!(alone["couple"], Value::Null);

    let cleo = server.device().await;
    let code = server.code(&ben).await;
    assert_eq!(server.join(&cleo, &code).await, StatusCode::NO_CONTENT);
    let fresh = server.sync(&cleo, json!({ "couple": couple })).await;
    assert_ne!(fresh["couple"], couple);
    assert_eq!(fresh["partner"], Value::Null);
    assert_eq!(fresh["plots"], json!([]));
}

#[tokio::test]
async fn phones_that_never_paired_are_forgotten() {
    let server = Server::new();
    let (ana, _) = server.couple().await;
    let single = server.device().await;
    server.pass(24 * 60 * 60 + 1);
    server.device().await;
    let (status, _) = server.post("/v1/sync", &single, request(json!({}))).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    server.sync(&ana, json!({})).await;
}

#[tokio::test]
async fn strangers_cannot_fill_the_disk() {
    let server = Server::new();
    let (ana, _) = server.couple().await;
    for stranger in 2..1_000 {
        let address = format!("192.0.2.{}", stranger / 50);
        assert_eq!(server.register(&address).await, StatusCode::CREATED);
    }
    let (status, body) = server.post("/v1/devices", "", json!({})).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(body["error"], "full");
    server.sync(&ana, json!({})).await;

    server.pass(25 * 60 * 60);
    server.device().await;
}

#[tokio::test]
async fn one_phone_cannot_sync_without_end() {
    let server = Server::new();
    let (ana, ben) = server.couple().await;
    for _ in 0..60 {
        server.sync(&ana, json!({})).await;
    }
    let (status, _) = server.post("/v1/sync", &ana, request(json!({}))).await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    server.sync(&ben, json!({})).await;
    server.pass(60);
    server.sync(&ana, json!({})).await;
}

#[tokio::test]
async fn nonsense_is_refused() {
    let server = Server::new();
    let (ana, _) = server.couple().await;
    let couple = server.sync(&ana, json!({})).await["couple"].clone();
    let mut bad = vec![
        request(json!({ "since": -1 })),
        request(json!({ "push_token": "" })),
        request(json!({ "flares": [] })),
        json!({}),
    ];
    for (field, value) in [
        ("name", json!("")),
        ("name", json!("x".repeat(21))),
        ("name", json!("a\nb")),
        ("animal", json!("a b")),
        ("drunk_ml", json!(10_001)),
        ("drunk_ml", json!(-1)),
        ("day_ends_at", json!(i64::MAX)),
        ("last_drink_at", json!(-1)),
        ("note", json!("secret")),
    ] {
        let mut body = request(json!({}));
        body["status"][field] = value;
        bad.push(body);
    }
    for (field, value) in [
        ("month", json!("2026-13")),
        ("month", json!("2199-01")),
        ("month", json!("26-12")),
        ("month", json!("2026-1é")),
        ("cell", json!(500)),
        ("item", json!("iris")),
        ("item", json!("")),
        ("fullness", json!(4)),
    ] {
        let mut wrong = plot(1, json!("IRIS"), true);
        wrong[field] = value;
        bad.push(request(json!({ "couple": couple, "plots": [wrong] })));
    }
    for body in bad {
        let (status, _) = server.post("/v1/sync", &ana, body.clone()).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    }
    let huge = json!({ "code": "A".repeat(300_000) });
    let (status, _) = server.post("/v1/couple", &ana, huge).await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
}

#[tokio::test]
async fn health_answers_without_a_token() {
    let server = Server::new();
    let (status, _) = server.call("GET", "/healthz", "", Value::Null).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
}
