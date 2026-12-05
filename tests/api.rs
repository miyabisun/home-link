#![cfg(test)]

#[path = "support/scratch.rs"]
mod scratch;

use scratch::Scratch;
use std::fmt::Write as _;
use std::{
    net::SocketAddr,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use axum::{
    Router,
    body::{Body, to_bytes},
    http::{Request, StatusCode},
};
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio_tungstenite::tungstenite::Message;
use tower::ServiceExt;

const QR: &str = "MT:Y.K9042C00KA0648G00";
// The same device as `QR` (passcode 20202021, discriminator 3840).
const MANUAL: &str = "34970112332";

fn app() -> Router {
    home_link::app(home_link::open_db(":memory:").unwrap(), None)
}

async fn call(app: &Router, method: &str, uri: &str, body: Option<Value>) -> (StatusCode, Value) {
    let request = Request::builder().method(method).uri(uri);
    let request = match body {
        Some(body) => request
            .header("content-type", "application/json")
            .body(Body::from(body.to_string())),
        None => request.body(Body::empty()),
    }
    .unwrap();
    let response = app.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    let value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, value)
}

/// Two connections to a fresh in-memory ledger: one for the app, one for the
/// test to record devices in, as only commissioning does through the API.
fn ledger() -> (rusqlite::Connection, rusqlite::Connection) {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    let uri = format!("file:ledger-{n}?mode=memory&cache=shared");
    let open = || home_link::open_db(&uri).unwrap();
    (open(), open())
}

/// An app on a fresh `ledger()`, with the test's connection to it.
fn ledger_app() -> (Router, rusqlite::Connection) {
    let (db, sql) = ledger();
    (home_link::app(db, None), sql)
}

/// Records `device` (a code and identifiers as stored, `name`) and
/// returns it as `GET /api/devices/{id}` shows it.
async fn add_device(app: &Router, db: &rusqlite::Connection, device: Value) -> Value {
    let text = |key| device.get(key).and_then(Value::as_str);
    db.execute(
        "INSERT INTO devices (qr_payload, vendor, serial_number, mac, name)
         VALUES (?1, ?2, ?3, ?4, ?5)",
        rusqlite::params![
            text("qr_payload").or(text("manual_code")),
            text("vendor"),
            text("serial_number"),
            text("mac"),
            text("name").unwrap_or(""),
        ],
    )
    .unwrap();
    let uri = format!("/api/devices/{}", db.last_insert_rowid());
    let (status, device) = call(app, "GET", &uri, None).await;
    assert_eq!(status, StatusCode::OK, "{device}");
    device
}

#[tokio::test]
async fn health_endpoints_respond() {
    let app = app();
    let (status, body) = call(&app, "GET", "/api/health", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        body,
        json!({ "status": "ok", "version": env!("CARGO_PKG_VERSION") })
    );
    let (status, _) = call(&app, "GET", "/api/missing", None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

/// `GET /healthz`: its status and text.
async fn healthz(app: &Router) -> (StatusCode, String) {
    let request = Request::builder()
        .uri("/healthz")
        .body(Body::empty())
        .unwrap();
    let response = app.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    (status, String::from_utf8(bytes.to_vec()).unwrap())
}

#[tokio::test]
async fn a_periodic_task_that_panics_is_started_again_and_healthz_tells() {
    let home = home_link::Home::new(home_link::open_db(":memory:").unwrap(), None);
    let app = home.router();
    assert_eq!(healthz(&app).await, (StatusCode::OK, "ok\n".into()));

    let runs = Arc::new(AtomicUsize::new(0));
    let counted = runs.clone();
    home.supervise("flaky", move |_| {
        let runs = counted.clone();
        async move {
            assert!(
                runs.fetch_add(1, Ordering::SeqCst) > 0,
                "the first run panics"
            );
            std::future::pending::<()>().await;
        }
    });
    within("the second run", Duration::from_secs(5), async {
        while runs.load(Ordering::SeqCst) < 2 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await;
    let (status, text) = healthz(&app).await;
    assert_eq!(status, StatusCode::OK, "{text}");
    assert!(text.starts_with("ok\n"), "{text}");
    assert!(text.contains("flaky running restarts=1"), "{text}");

    // A loop that ends is not started again, and the server is no longer healthy.
    home.supervise("ending", |_| async {});
    within("the end", Duration::from_secs(5), async {
        while healthz(&app).await.0 == StatusCode::OK {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await;
    let (status, text) = healthz(&app).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{text}");
    assert!(text.contains("ending stopped restarts=0"), "{text}");
}

const TAPO: &str = "AABBCCDDEEFF";

#[tokio::test]
async fn devices_hide_their_codes_in_list_but_not_alone() {
    let (app, sql) = ledger_app();
    let qr = add_device(&app, &sql, json!({ "qr_payload": QR })).await;
    let manual = json!({ "manual_code": MANUAL, "name": "電球" });
    let manual = add_device(&app, &sql, manual).await;
    let tapo = json!({ "vendor": "Tapo", "serial_number": TAPO });
    let tapo = add_device(&app, &sql, tapo).await;

    let (status, devices) = call(&app, "GET", "/api/devices", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(devices.as_array().unwrap().len(), 3);
    assert_eq!(devices[1]["name"], "電球");
    assert_eq!(devices[2]["serial_number"], TAPO);
    assert!(!devices.to_string().contains("Y.K9042C00"));
    assert!(!devices.to_string().contains("3497"));

    assert_eq!(qr["qr_payload"], QR);
    assert!(qr.get("manual_code").is_none());
    assert_eq!(manual["manual_code"], MANUAL);
    assert!(manual.get("qr_payload").is_none());
    assert!(tapo.get("qr_payload").is_none() && tapo.get("manual_code").is_none());

    let uri = format!("/api/devices/{}", manual["id"]);
    let (status, _) = call(&app, "DELETE", &uri, None).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, error) = call(&app, "GET", &uri, None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(error["error"], "device_not_found");
}

#[test]
fn opening_a_ledger_from_the_code_only_schema_keeps_its_devices() {
    let scratch = Scratch::new("migrate");
    let path = scratch.path().join("home-link.db");
    let old = rusqlite::Connection::open(&path).unwrap();
    old.execute_batch(
        "CREATE TABLE rooms (id INTEGER PRIMARY KEY, name TEXT NOT NULL UNIQUE);
        CREATE TABLE devices (
            id INTEGER PRIMARY KEY,
            room_id INTEGER NOT NULL REFERENCES rooms(id) ON DELETE RESTRICT,
            qr_payload TEXT NOT NULL UNIQUE,
            name TEXT NOT NULL DEFAULT '',
            created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%SZ', 'now'))
        );
        INSERT INTO rooms (name) VALUES ('寝室');
        INSERT INTO devices (room_id, qr_payload, name) VALUES (1, '34970112332', '電球');",
    )
    .unwrap();
    drop(old);

    for round in 0..2 {
        let db = home_link::open_db(path.to_str().unwrap()).unwrap();
        let row: (String, String, Option<String>, i64) = db
            .query_row(
                "SELECT qr_payload, name, serial_number,
                    (SELECT count(*) FROM device_labels WHERE device_id = devices.id)
                 FROM devices WHERE id = 1",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )
            .unwrap();
        // Adjusted by the schedule before, it is under the auto label.
        assert_eq!(row, ("34970112332".into(), "電球".into(), None, 1));
        db.execute(
            "INSERT INTO devices (vendor, serial_number) VALUES ('Tapo', ?1)",
            [format!("S{round}")],
        )
        .unwrap();
    }
}

/// Serves one `get_nodes` result the way matterjs-server does: a server
/// info message on connect, then the result under the request's message id.
async fn fake_matter_server(nodes: Value) -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        loop {
            let (stream, _) = listener.accept().await.unwrap();
            let mut ws = tokio_tungstenite::accept_async(stream).await.unwrap();
            let info = json!({ "fabric_id": 1, "schema_version": 13 });
            ws.send(Message::text(info.to_string())).await.unwrap();
            while let Some(Ok(Message::Text(text))) = ws.next().await {
                let command: Value = serde_json::from_str(&text).unwrap();
                assert_eq!(command["command"], "get_nodes");
                let event = json!({ "event": "node_updated", "data": {} });
                ws.send(Message::text(event.to_string())).await.unwrap();
                let reply = json!({ "message_id": command["message_id"], "result": nodes });
                ws.send(Message::text(reply.to_string())).await.unwrap();
            }
        }
    });
    addr
}

#[tokio::test]
async fn status_locates_ledger_devices_on_the_matter_server() {
    let nodes = json!([
        { "node_id": 1, "attributes": { "0/40/1": "Aqara", "0/40/15": "hub", "3/57/1": "Aqara", "3/57/15": "54ef441001372c4c" }},
        { "node_id": 5, "attributes": { "0/40/1": "Tapo", "0/40/15": TAPO }},
    ]);
    let addr = fake_matter_server(nodes).await;
    let (db, sql) = ledger();
    let app = home_link::app(db, Some(format!("ws://{addr}/ws")));
    for body in [
        json!({ "vendor": "Tapo", "serial_number": TAPO, "name": "A" }),
        json!({ "vendor": "Aqara", "serial_number": "54ef441001372c4c", "name": "B" }),
        json!({ "vendor": "Tapo", "serial_number": "AABBCCDD0000", "name": "C" }),
        json!({ "manual_code": MANUAL, "name": "D" }),
    ] {
        add_device(&app, &sql, body).await;
    }

    let (status, body) = call(&app, "GET", "/api/status", None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["version"], env!("CARGO_PKG_VERSION"));
    let seen: Vec<_> = body["devices"]
        .as_array()
        .unwrap()
        .iter()
        .map(|d| {
            (
                d["name"].clone(),
                d["visible"].clone(),
                d["node_id"].clone(),
                d["endpoint"].clone(),
            )
        })
        .collect();
    assert_eq!(
        seen,
        [
            (json!("A"), json!(true), json!(5), json!(0)),
            (json!("B"), json!(true), json!(1), json!(3)),
            (json!("C"), json!(false), Value::Null, Value::Null),
            (json!("D"), json!(false), Value::Null, Value::Null),
        ]
    );
    assert!(!body.to_string().contains("3497"));
}

#[tokio::test]
async fn a_serial_number_in_another_case_is_the_same_device() {
    // The bridge reports the serial in lower case, the ledger holds it as printed on the box.
    let nodes = json!([
        { "node_id": 1, "attributes": { "0/40/1": "Aqara", "0/40/15": "hub", "3/57/1": "Aqara", "3/57/15": "54ef441001372c4c" }},
        { "node_id": 5, "attributes": { "0/40/1": "Tapo", "0/40/15": TAPO }},
    ]);
    let addr = fake_matter_server(nodes).await;
    let (db, sql) = ledger();
    let app = home_link::app(db, Some(format!("ws://{addr}/ws")));
    for body in [
        json!({ "vendor": "Aqara", "serial_number": "54EF441001372C4C", "name": "B" }),
        json!({ "vendor": "Tapo", "serial_number": TAPO.to_lowercase(), "name": "A" }),
    ] {
        add_device(&app, &sql, body).await;
    }
    let (status, body) = call(&app, "GET", "/api/status", None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let seen: Vec<_> = body["devices"]
        .as_array()
        .unwrap()
        .iter()
        .map(|d| {
            (
                d["name"].clone(),
                d["node_id"].clone(),
                d["endpoint"].clone(),
            )
        })
        .collect();
    assert_eq!(
        seen,
        [
            (json!("B"), json!(1), json!(3)),
            (json!("A"), json!(5), json!(0)),
        ]
    );
}

#[tokio::test]
async fn status_reports_an_unset_or_unreachable_matter_server() {
    let (status, error) = call(&app(), "GET", "/api/status", None).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(error["error"], "matter_server_not_configured");

    let closed = TcpListener::bind("127.0.0.1:0")
        .await
        .unwrap()
        .local_addr()
        .unwrap();
    let db = home_link::open_db(":memory:").unwrap();
    let app = home_link::app(db, Some(format!("ws://{closed}/ws")));
    let (status, error) = call(&app, "GET", "/api/status", None).await;
    assert_eq!(status, StatusCode::BAD_GATEWAY);
    assert_eq!(error["error"], "matter_server_unreachable");
}

/// `(node_id, path, value)` to set on the served attributes.
type Edits = Arc<Mutex<Vec<(u64, &'static str, Value)>>>;

/// How the fake matterjs-server answers `device_command`.
#[derive(Clone, Default)]
struct Fake {
    /// `(node_id, endpoint)` answered with an error.
    failing: Vec<(u64, u64)>,
    /// `(node_id, endpoint)` never answered.
    silent: Vec<(u64, u64)>,
    /// Close the connection when the first command to a light arrives.
    drop_first: bool,
    /// `(node_id, endpoint)` read as off although `get_nodes` serves it on.
    read_off: Vec<(u64, u64)>,
    /// Off is accepted but the lights stay on, as if switched on again by other means.
    ignore_off: bool,
    /// `(node_id, endpoint)` whose On is accepted before the bridge reports it:
    /// the served and read On/Off stay off.
    late_on: Vec<(u64, u64)>,
    /// `(node_id, endpoint)` that leaves its first command unanswered.
    silent_first: Vec<(u64, u64)>,
    /// `(node_id, endpoint)` that leaves its first so many commands unanswered.
    silent_for: Vec<((u64, u64), usize)>,
    /// `(node_id, endpoint)` answering its commands only after the milliseconds given.
    delayed: Vec<((u64, u64), u64)>,
    /// `(node_id, endpoint)` whose On/Off reads are never answered.
    silent_reads: Vec<(u64, u64)>,
    /// Only the first `get_nodes` on each connection is answered.
    nodes_once: bool,
    /// `(node_id, endpoint)` whose commands matterjs-server fails itself, with these details.
    server_errors: Vec<((u64, u64), &'static str)>,
    /// Milliseconds every reply, `get_nodes` included, waits; changeable while serving.
    slow_ms: Arc<std::sync::atomic::AtomicU64>,
    /// `(node_id, path, value)` set on the served attributes before the next `get_nodes`, as by
    /// a light switched off and on at the wall; changeable while serving.
    edits: Edits,
}

/// Serves `get_nodes` and On/Off `device_command` the way matterjs-server does,
/// applying each command to the served On/Off attribute and recording it.
#[allow(
    clippy::too_many_lines,
    reason = "one stand-in answering every command as matterjs-server does"
)]
async fn fake_light_server(
    nodes: Value,
    fake: Fake,
) -> (SocketAddr, Arc<Mutex<Vec<Value>>>, Arc<Mutex<usize>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let commands = Arc::new(Mutex::new(Vec::new()));
    let connections = Arc::new(Mutex::new(0));
    let nodes = Arc::new(Mutex::new(nodes));
    let (seen, count) = (commands.clone(), connections.clone());
    let answered = Arc::new(Mutex::new(Vec::new()));
    let dropped = std::sync::atomic::AtomicBool::new(false);
    tokio::spawn(async move {
        loop {
            let (stream, _) = listener.accept().await.unwrap();
            let mut ws = tokio_tungstenite::accept_async(stream).await.unwrap();
            *count.lock().unwrap() += 1;
            let info = json!({ "fabric_id": 1, "schema_version": 13 });
            // A client that gave up waiting for this connection has gone.
            if ws.send(Message::text(info.to_string())).await.is_err() {
                continue;
            }
            // Delayed replies with when they are due.
            let mut later: Vec<(tokio::time::Instant, Value)> = Vec::new();
            let mut nodes_read = false;
            'connection: loop {
                let due = later.iter().map(|(at, _)| *at).min();
                let message = tokio::select! {
                    message = ws.next() => message,
                    () = tokio::time::sleep_until(due.unwrap_or_else(tokio::time::Instant::now)), if due.is_some() => {
                        let now = tokio::time::Instant::now();
                        for (_, reply) in later.extract_if(.., |(at, _)| *at <= now) {
                            // The client may have given up on the connection meanwhile.
                            if ws.send(Message::text(reply.to_string())).await.is_err() {
                                break 'connection;
                            }
                        }
                        continue;
                    }
                };
                let Some(Ok(Message::Text(text))) = message else {
                    break;
                };
                let command: Value = serde_json::from_str(&text).unwrap();
                let id = command["message_id"].clone();
                let reply = match command["command"].as_str().unwrap() {
                    "get_nodes" if fake.nodes_once && nodes_read => continue,
                    "get_nodes" => {
                        nodes_read = true;
                        let mut nodes = nodes.lock().unwrap();
                        for (node_id, path, value) in fake.edits.lock().unwrap().drain(..) {
                            for node in nodes.as_array_mut().unwrap() {
                                if node["node_id"] == node_id {
                                    node["attributes"][path] = value.clone();
                                }
                            }
                        }
                        json!({ "message_id": id, "result": *nodes })
                    }
                    "read_attribute" => {
                        seen.lock().unwrap().push(command.clone());
                        let args = &command["args"];
                        let node_id = args["node_id"].as_u64().unwrap();
                        let path = args["attribute_path"][0].as_str().unwrap().to_owned();
                        let endpoint: u64 = path.split('/').next().unwrap().parse().unwrap();
                        if fake.silent_reads.contains(&(node_id, endpoint)) {
                            continue;
                        }
                        let value = if fake.read_off.contains(&(node_id, endpoint)) {
                            json!(false)
                        } else {
                            nodes
                                .lock()
                                .unwrap()
                                .as_array()
                                .unwrap()
                                .iter()
                                .find(|n| n["node_id"] == node_id)
                                .map_or(Value::Null, |n| n["attributes"][&path].clone())
                        };
                        json!({ "message_id": id, "result": { path: value } })
                    }
                    "device_command" => {
                        seen.lock().unwrap().push(command["args"].clone());
                        if fake.drop_first && !dropped.swap(true, Ordering::Relaxed) {
                            break;
                        }
                        let args = &command["args"];
                        let target = (
                            args["node_id"].as_u64().unwrap(),
                            args["endpoint_id"].as_u64().unwrap(),
                        );
                        if fake.silent.contains(&target) {
                            continue;
                        }
                        if let Some((_, times)) = fake.silent_for.iter().find(|(t, _)| *t == target)
                        {
                            let mut answered = answered.lock().unwrap();
                            if answered.iter().filter(|t| **t == target).count() < *times {
                                answered.push(target);
                                continue;
                            }
                        }
                        if fake.silent_first.contains(&target) {
                            let mut answered = answered.lock().unwrap();
                            if !answered.contains(&target) {
                                answered.push(target);
                                continue;
                            }
                        }
                        if let Some((_, details)) =
                            fake.server_errors.iter().find(|(t, _)| *t == target)
                        {
                            json!({ "message_id": id, "error_code": 0, "details": details })
                        } else if fake.failing.contains(&target) {
                            // The device answered with an Interaction Model status: FAILURE.
                            json!({ "message_id": id, "error_code": 0, "details": "failed", "status": 1 })
                        } else {
                            // The light takes the level and colour temperature sent.
                            let payload = &args["payload"];
                            for (field, path) in [
                                ("level", "8/0"),
                                ("colorTemperatureMireds", "768/7"),
                                ("newMode", "80/3"),
                            ] {
                                if let Some(value) = payload.get(field) {
                                    for node in nodes.lock().unwrap().as_array_mut().unwrap() {
                                        if node["node_id"] == target.0 {
                                            node["attributes"][format!("{}/{path}", target.1)] =
                                                value.clone();
                                        }
                                    }
                                }
                            }
                            let lights = args["command_name"] == "MoveToLevelWithOnOff";
                            if (args["cluster_id"] == 6 || lights)
                                && !(fake.ignore_off && args["command_name"] == "Off")
                                && !(fake.late_on.contains(&target)
                                    && args["command_name"] != "Off")
                            {
                                let on = args["command_name"] == "On" || lights;
                                for node in nodes.lock().unwrap().as_array_mut().unwrap() {
                                    if node["node_id"] == target.0 {
                                        node["attributes"][format!("{}/6/0", target.1)] = json!(on);
                                    }
                                }
                            }
                            let reply = json!({ "message_id": id, "result": null });
                            if let Some((_, ms)) = fake.delayed.iter().find(|(t, _)| *t == target) {
                                let at = tokio::time::Instant::now() + Duration::from_millis(*ms);
                                later.push((at, reply));
                                continue;
                            }
                            reply
                        }
                    }
                    "write_attribute" => {
                        let args = &command["args"];
                        let path = args["attribute_path"].as_str().unwrap().to_owned();
                        let endpoint: u64 = path.split('/').next().unwrap().parse().unwrap();
                        let target = (args["node_id"].as_u64().unwrap(), endpoint);
                        seen.lock().unwrap().push(json!({
                            "write": args["node_id"], "path": path, "value": args["value"],
                        }));
                        if fake.silent.contains(&target) {
                            continue;
                        }
                        for node in nodes.lock().unwrap().as_array_mut().unwrap() {
                            if node["node_id"] == target.0 {
                                node["attributes"][&path] = args["value"].clone();
                            }
                        }
                        json!({ "message_id": id, "result": [{ "Path": {}, "Status": 0 }] })
                    }
                    other => panic!("unexpected command {other}"),
                };
                let slow = fake.slow_ms.load(Ordering::Relaxed);
                if slow > 0 {
                    later.push((
                        tokio::time::Instant::now() + Duration::from_millis(slow),
                        reply,
                    ));
                    continue;
                }
                ws.send(Message::text(reply.to_string())).await.unwrap();
            }
        }
    });
    (addr, commands, connections)
}

/// A bridge with an unreachable and a reachable bulb, a Wi-Fi bulb, an
/// unavailable node and a plug, as matterjs-server serves them.
fn home_nodes() -> Value {
    json!([
        { "node_id": 1, "available": true, "attributes": {
            "0/40/1": "Aqara", "0/40/15": "hub", "0/40/3": "Aqara Hub M3",
            "2/29/0": [{ "0": 19, "1": 2 }, { "0": 268, "1": 4 }], "2/6/0": false,
            "2/57/1": "Aqara", "2/57/15": "t2-a", "2/57/3": "Aqara LED Bulb T2", "2/57/17": false,
            "3/29/0": [{ "0": 19, "1": 2 }, { "0": 268, "1": 4 }], "3/6/0": false,
            "3/57/1": "Aqara", "3/57/15": "t2-b", "3/57/3": "Aqara LED Bulb T2", "3/57/17": true,
        }},
        { "node_id": 5, "available": true, "attributes": {
            "0/40/1": "Tapo", "0/40/15": TAPO, "0/40/3": "Smart Multicolor Bulb",
            "1/29/0": [{ "0": 269, "1": 1 }], "1/6/0": false,
        }},
        { "node_id": 16, "available": false, "attributes": {
            "0/40/1": "Uascent", "0/40/15": "beam", "0/40/3": "Smart Bulb",
            "1/29/0": [{ "0": 269, "1": 1 }], "1/6/0": true,
        }},
        { "node_id": 20, "available": true, "attributes": {
            "1/29/0": [{ "0": 266, "1": 1 }], "1/6/0": false,
        }},
    ])
}

async fn light_app(addr: SocketAddr) -> (Router, rusqlite::Connection) {
    let (db, sql) = ledger();
    let app = home_link::app(db, Some(format!("ws://{addr}/ws")));
    for body in [
        json!({ "vendor": "Tapo", "serial_number": TAPO, "name": "読書灯" }),
        json!({ "vendor": "Aqara", "serial_number": "t2-b", "name": "台所" }),
        json!({ "vendor": "Tapo", "serial_number": "gone", "name": "消えた灯" }),
    ] {
        add_device(&app, &sql, body).await;
    }
    (app, sql)
}

fn results(body: &Value, field: &str) -> Vec<(Value, Value, Value, Value)> {
    body["lights"]
        .as_array()
        .unwrap()
        .iter()
        .map(|l| {
            (
                l["node_id"].clone(),
                l["endpoint"].clone(),
                l["name"].clone(),
                l[field].clone(),
            )
        })
        .collect()
}

#[tokio::test]
async fn all_lights_switch_on_and_off_and_report_each_result() {
    let (addr, commands, _) = fake_light_server(home_nodes(), Fake::default()).await;
    let (app, _) = light_app(addr).await;

    let (status, body) = call(&app, "POST", "/api/lights/on", None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        (
            &body["action"],
            &body["switched"],
            &body["no_response"],
            &body["failed"],
            &body["missing"]
        ),
        (&json!("on"), &json!(2), &json!(2), &json!(0), &json!(1))
    );
    assert_eq!(
        results(&body, "result"),
        [
            (
                json!(1),
                json!(2),
                json!("Aqara LED Bulb T2"),
                json!("no_response")
            ),
            (json!(1), json!(3), json!("台所"), json!("switched")),
            (json!(5), json!(1), json!("読書灯"), json!("switched")),
            (
                json!(16),
                json!(1),
                json!("Smart Bulb"),
                json!("no_response")
            ),
        ]
    );
    assert_eq!(
        body["missing_devices"],
        json!([{ "id": 3, "name": "消えた灯", "state": "left_fabric", "left_at": null }])
    );
    let sent: Vec<_> = commands
        .lock()
        .unwrap()
        .iter()
        .map(|c| {
            (
                c["node_id"].clone(),
                c["endpoint_id"].clone(),
                c["cluster_id"].clone(),
                c["command_name"].clone(),
            )
        })
        .collect();
    assert_eq!(
        sent,
        [
            (json!(1), json!(3), json!(6), json!("On")),
            (json!(5), json!(1), json!(6), json!("On"))
        ]
    );

    let (status, body) = call(&app, "GET", "/api/lights", None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        (
            &body["on"],
            &body["off"],
            &body["no_response"],
            &body["missing"]
        ),
        (&json!(2), &json!(0), &json!(2), &json!(1))
    );
    assert_eq!(
        results(&body, "state"),
        [
            (
                json!(1),
                json!(2),
                json!("Aqara LED Bulb T2"),
                json!("no_response")
            ),
            (json!(1), json!(3), json!("台所"), json!("on")),
            (json!(5), json!(1), json!("読書灯"), json!("on")),
            (
                json!(16),
                json!(1),
                json!("Smart Bulb"),
                json!("no_response")
            ),
        ]
    );

    let (_, body) = call(&app, "POST", "/api/lights/off", None).await;
    assert_eq!(
        (&body["action"], &body["switched"]),
        (&json!("off"), &json!(2))
    );
    let (_, body) = call(&app, "GET", "/api/lights", None).await;
    assert_eq!((&body["on"], &body["off"]), (&json!(0), &json!(2)));
}

#[tokio::test]
async fn lights_that_fail_or_never_answer_are_not_counted_as_switched() {
    let fake = Fake {
        failing: vec![(5, 1)],
        silent: vec![(1, 3)],
        ..Fake::default()
    };
    let (addr, _, _) = fake_light_server(home_nodes(), fake).await;
    let (app, _) = light_app(addr).await;

    let (status, body) = call(&app, "POST", "/api/lights/off", None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        (&body["switched"], &body["no_response"], &body["failed"]),
        (&json!(0), &json!(3), &json!(1))
    );
    assert_eq!(body["lights"][1]["result"], "no_response");
    assert_eq!(body["lights"][2]["result"], "failed");
}

#[tokio::test]
async fn switching_reconnects_when_the_connection_drops() {
    let fake = Fake {
        drop_first: true,
        ..Fake::default()
    };
    let (addr, commands, connections) = fake_light_server(home_nodes(), fake).await;
    let (app, _) = light_app(addr).await;
    // Recording the ledger reads the nodes too.
    let before = *connections.lock().unwrap();

    let (status, body) = call(&app, "POST", "/api/lights/on", None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        (&body["switched"], &body["no_response"]),
        (&json!(2), &json!(2))
    );
    assert_eq!(*connections.lock().unwrap() - before, 2);
    // On is absolute, so the light commanded before the drop is commanded again.
    assert_eq!(commands.lock().unwrap().len(), 3);
}

#[tokio::test]
async fn lights_that_miss_the_first_on_are_sent_it_again() {
    let fake = Fake {
        silent_first: vec![(5, 1)],
        ..Fake::default()
    };
    let (addr, commands, _) = fake_light_server(home_nodes(), fake).await;
    let (app, _) = light_app(addr).await;

    let (status, body) = call(&app, "POST", "/api/lights/on", None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        (&body["switched"], &body["no_response"]),
        (&json!(2), &json!(2))
    );
    assert_eq!(body["lights"][2]["result"], "switched");
    let to_tapo = commands
        .lock()
        .unwrap()
        .iter()
        .filter(|c| c["node_id"] == 5 && c["command_name"] == "On")
        .count();
    assert_eq!(to_tapo, 2);
}

/// Within this a request switching lights answers, however many of them stay silent.
const ANSWERED_WITHIN: Duration = Duration::from_secs(3);

#[tokio::test]
async fn a_light_that_answers_late_counts_as_switched() {
    let fake = Fake {
        delayed: vec![((5, 1), 2300)],
        ..Fake::default()
    };
    let (addr, _, _) = fake_light_server(home_nodes(), fake).await;
    let (app, _) = light_app(addr).await;

    let started = tokio::time::Instant::now();
    let (status, body) = call(&app, "POST", "/api/lights/on", None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(
        started.elapsed() < ANSWERED_WITHIN,
        "{:?}",
        started.elapsed()
    );
    assert_eq!(body["lights"][2]["result"], "switched", "{body}");
    assert_eq!(body["switched"], 2, "{body}");
}

#[tokio::test]
async fn a_silent_light_does_not_hold_up_the_others() {
    let fake = Fake {
        silent: vec![(1, 3)],
        ..Fake::default()
    };
    let (addr, _, _) = fake_light_server(home_nodes(), fake).await;
    let (app, sql) = light_app(addr).await;
    let room = create_label(&app, json!({ "name": "room" })).await;
    for id in [1, 2] {
        let device = json!({ "id": id });
        assert_eq!(assign(&app, &device, &[&room]).await.0, StatusCode::OK);
    }
    drop(sql);

    for uri in ["/api/lights/off", "/api/labels/1/on", "/api/labels/1/off"] {
        let started = tokio::time::Instant::now();
        let (status, body) = call(&app, "POST", uri, None).await;
        assert_eq!(status, StatusCode::OK, "{uri} {body}");
        assert!(
            started.elapsed() < ANSWERED_WITHIN,
            "{uri} {:?}",
            started.elapsed()
        );
        let entries = body.get("lights").or(body.get("devices")).unwrap();
        let outcome = |name: &str| {
            entries
                .as_array()
                .unwrap()
                .iter()
                .find(|e| e["name"] == name)
                .map(|e| e["result"].clone())
        };
        assert_eq!(outcome("台所"), Some(json!("no_response")), "{uri} {body}");
        assert_eq!(outcome("読書灯"), Some(json!("switched")), "{uri} {body}");
    }
}

#[tokio::test]
async fn results_gathered_before_the_deadline_are_returned() {
    // The light that stays silent is sent its command again after the nodes are read
    // again, which never answers.
    let fake = Fake {
        silent: vec![(1, 3)],
        nodes_once: true,
        ..Fake::default()
    };
    let (addr, _, _) = fake_light_server(home_nodes(), fake).await;
    let (app, _) = light_app(addr).await;

    let started = tokio::time::Instant::now();
    let (status, body) = call(&app, "POST", "/api/lights/on", None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(
        started.elapsed() < ANSWERED_WITHIN,
        "{:?}",
        started.elapsed()
    );
    assert_eq!(
        (&body["switched"], &body["no_response"]),
        (&json!(1), &json!(3)),
        "{body}"
    );
    assert_eq!(body["lights"][1]["result"], "no_response");
    assert_eq!(body["lights"][2]["result"], "switched");
}

#[tokio::test]
async fn devices_and_switch_results_tell_the_network_each_device_runs_on() {
    let nodes = json!([
        { "node_id": 5, "available": true, "attributes": {
            "0/40/1": "Tapo", "0/40/15": TAPO, "0/49/65532": 1,
            "1/29/0": [{ "0": 269, "1": 1 }], "1/6/0": false,
        }},
        { "node_id": 26, "available": true, "attributes": {
            "0/40/1": "Aqara", "0/40/15": "t2-thread", "0/49/65532": 2,
            "1/29/0": [{ "0": 268, "1": 1 }], "1/6/0": false,
        }},
    ]);
    let fake = Fake {
        silent: vec![(26, 1)],
        ..Fake::default()
    };
    let (addr, _, _) = fake_light_server(nodes, fake).await;
    let (db, sql) = ledger();
    let app = home_link::app(db, Some(format!("ws://{addr}/ws")));
    add_device(
        &app,
        &sql,
        json!({ "vendor": "Tapo", "serial_number": TAPO, "name": "読書灯" }),
    )
    .await;
    add_device(
        &app,
        &sql,
        json!({ "vendor": "Aqara", "serial_number": "t2-thread", "name": "台所" }),
    )
    .await;

    let (_, devices) = call(&app, "GET", "/api/devices", None).await;
    let networks: Vec<_> = devices
        .as_array()
        .unwrap()
        .iter()
        .map(|d| (d["name"].clone(), d["network"].clone()))
        .collect();
    assert_eq!(
        networks,
        [
            (json!("読書灯"), json!("wifi")),
            (json!("台所"), json!("thread"))
        ]
    );
    let (status, body) = call(&app, "POST", "/api/lights/off", None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let entries: Vec<_> = body["lights"]
        .as_array()
        .unwrap()
        .iter()
        .map(|l| (l["name"].clone(), l["network"].clone(), l["result"].clone()))
        .collect();
    assert_eq!(
        entries,
        [
            (json!("読書灯"), json!("wifi"), json!("switched")),
            (json!("台所"), json!("thread"), json!("no_response")),
        ]
    );
}

#[tokio::test]
async fn lights_report_an_unset_or_unreachable_matter_server() {
    for (method, uri) in [
        ("GET", "/api/lights"),
        ("POST", "/api/lights/on"),
        ("POST", "/api/lights/off"),
    ] {
        let (status, error) = call(&app(), method, uri, None).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(error["error"], "matter_server_not_configured");
    }
    let closed = TcpListener::bind("127.0.0.1:0")
        .await
        .unwrap()
        .local_addr()
        .unwrap();
    let app = home_link::app(
        home_link::open_db(":memory:").unwrap(),
        Some(format!("ws://{closed}/ws")),
    );
    for (method, uri) in [("GET", "/api/lights"), ("POST", "/api/lights/on")] {
        let (status, error) = call(&app, method, uri, None).await;
        assert_eq!(status, StatusCode::BAD_GATEWAY);
        assert_eq!(error["error"], "matter_server_unreachable");
    }
}

/// A T2 behind a bridge that is on, another unreachable, a Tapo that is on, one
/// that is off, an unavailable BEAMTEC, and a plain On/Off light, with the
/// level and colour temperature ranges matterjs-server serves.
fn tuning_nodes() -> Value {
    json!([
        { "node_id": 1, "available": true, "attributes": {
            "2/29/0": [{ "0": 268, "1": 4 }], "2/6/0": false, "2/8/0": 100,
            "2/768/65532": 16, "2/57/1": "Aqara", "2/57/15": "t2-a",
            "2/57/3": "Aqara LED Bulb T2", "2/57/17": false,
            "3/29/0": [{ "0": 268, "1": 4 }], "3/6/0": true, "3/8/0": 100, "3/8/2": 1, "3/8/3": 254,
            "3/768/65532": 16, "3/768/16395": 153, "3/768/16396": 370,
            "3/57/1": "Aqara", "3/57/15": "t2-b", "3/57/3": "Aqara LED Bulb T2", "3/57/17": true,
        }},
        { "node_id": 5, "available": true, "attributes": {
            "0/40/1": "Tapo", "0/40/15": TAPO, "0/40/3": "Smart Multicolor Bulb",
            "1/29/0": [{ "0": 269, "1": 1 }], "1/6/0": true, "1/8/0": 100, "1/8/2": 0,
            "1/768/65532": 25, "1/768/16395": 153, "1/768/16396": 400,
        }},
        { "node_id": 6, "available": true, "attributes": {
            "0/40/1": "Tapo", "0/40/15": "tapo-desk", "0/40/3": "Smart Multicolor Bulb",
            "1/29/0": [{ "0": 269, "1": 1 }], "1/6/0": false, "1/8/0": 100,
            "1/768/65532": 25, "1/768/16395": 153, "1/768/16396": 400,
        }},
        { "node_id": 16, "available": false, "attributes": {
            "0/40/1": "Uascent", "0/40/15": "beam",
            "0/40/3": "Smart Bulb", "1/29/0": [{ "0": 269, "1": 1 }], "1/6/0": true,
            "1/8/0": 100, "1/768/65532": 16, "1/768/16395": 142, "1/768/16396": 454,
        }},
        { "node_id": 30, "available": true, "attributes": {
            "0/40/1": "Plainco", "0/40/15": "plain",
            "1/29/0": [{ "0": 256, "1": 1 }], "1/6/0": true,
        }},
    ])
}

/// The vendor and serial number of every light `tuning_nodes` serves, in its order.
const TUNING_LIGHTS: [(&str, &str); 6] = [
    ("Aqara", "t2-a"),
    ("Aqara", "t2-b"),
    ("Tapo", TAPO),
    ("Tapo", "tapo-desk"),
    ("Uascent", "beam"),
    ("Plainco", "plain"),
];

fn config_from_yaml(yaml: &str) -> home_link::config::Config {
    home_link::config::parse(yaml).expect("test yaml must be valid")
}

/// Standard light curve used by lighting integration tests:
/// 22:00–24:00 holds level 102 / 3000K; 00:00–sunrise holds level 51 / 3000K;
/// sunrise–10:00 ramps to level 203 / 5000K; sunset–22:00 ramps back to 102 / 3000K.
fn lights_config() -> home_link::config::Config {
    config_from_yaml(
        r#"
lights:
  - at: "00:00"
    level: 51
    kelvin: 3000
    hold: true
  - at: sunrise
    earliest: "05:00"
    level: 102
    kelvin: 3000
  - at: "10:00"
    level: 203
    kelvin: 5000
  - at: sunset
    level: 203
    kelvin: 5000
  - at: "22:00"
    level: 102
    kelvin: 3000
    hold: true
"#,
    )
}

/// Standard aircon rule used by aircon integration tests.
fn aircon_config() -> home_link::config::Config {
    config_from_yaml(
        r"
aircon:
  default:
    cool_above: 25.0
    cool_to: 25
    stop_below: 22.0
    heat_below: 15.0
    heat_to: 20
    heat_until: 22.0
",
    )
}

/// A home over `tuning_nodes` whose lights are all in the ledger, unnamed, under the
/// auto label "ambient", with `config` loaded and the test's connection to the ledger.
async fn auto_home_with_config(
    addr: SocketAddr,
    clock: Option<fn() -> i64>,
    config: home_link::config::Config,
) -> (home_link::Home, Router, rusqlite::Connection) {
    let (db, sql) = ledger();
    let home = home_link::Home::new(db, Some(format!("ws://{addr}/ws"))).with_config(config);
    let home = match clock {
        Some(clock) => home.with_clock(clock),
        None => home,
    };
    let app = home.router();
    let ambient = create_label(&app, json!({ "name": "ambient", "auto": true })).await;
    for (vendor, serial) in TUNING_LIGHTS {
        let device = add_device(
            &app,
            &sql,
            json!({ "vendor": vendor, "serial_number": serial }),
        )
        .await;
        assert_eq!(assign(&app, &device, &[&ambient]).await.0, StatusCode::OK);
    }
    (home, app, sql)
}

async fn auto_home(
    addr: SocketAddr,
    clock: Option<fn() -> i64>,
) -> (home_link::Home, Router, rusqlite::Connection) {
    auto_home_with_config(addr, clock, lights_config()).await
}

/// 2026-10-05 23:00 in Tokyo: night, level 102 and 3000 K (333 mired).
const NIGHT: i64 = 1_791_208_800;

/// `(node_id, endpoint, cluster_id, command_name, payload)` of every command but On/Off.
fn tunings(commands: &Arc<Mutex<Vec<Value>>>) -> Vec<(Value, Value, Value, Value, Value)> {
    commands
        .lock()
        .unwrap()
        .iter()
        .filter(|c| c["cluster_id"].is_u64() && c["cluster_id"] != 6)
        .map(|c| {
            (
                c["node_id"].clone(),
                c["endpoint_id"].clone(),
                c["cluster_id"].clone(),
                c["command_name"].clone(),
                c["payload"].clone(),
            )
        })
        .collect()
}

fn reads(commands: &Arc<Mutex<Vec<Value>>>) -> Vec<(Value, Value)> {
    commands
        .lock()
        .unwrap()
        .iter()
        .filter(|c| c["command"] == "read_attribute")
        .map(|c| {
            (
                c["args"]["node_id"].clone(),
                c["args"]["attribute_path"].clone(),
            )
        })
        .collect()
}

fn decisions(run: &Value) -> Vec<(Value, Value, Value)> {
    run["lights"]
        .as_array()
        .unwrap()
        .iter()
        .map(|l| {
            (
                l["node_id"].clone(),
                l["endpoint"].clone(),
                l["decision"].clone(),
            )
        })
        .collect()
}

fn level(level: u64) -> Value {
    json!({ "level": level, "transitionTime": 300, "optionsMask": 0, "optionsOverride": 0 })
}

fn mireds(mireds: u64) -> Value {
    json!({ "colorTemperatureMireds": mireds, "transitionTime": 300, "optionsMask": 0, "optionsOverride": 0 })
}

#[tokio::test]
async fn scheduled_adjustment_writes_only_to_lights_read_as_on() {
    let fake = Fake {
        // Served as on, but the bulb itself answers off: it was switched off since.
        read_off: vec![(5, 1)],
        ..Fake::default()
    };
    let (addr, commands, _) = fake_light_server(tuning_nodes(), fake).await;
    let (home, app, _) = auto_home(addr, None).await;

    home.adjust(NIGHT, "scheduled").await;

    // The On/Off of every reachable light that can dim or change colour is read again.
    assert_eq!(
        reads(&commands),
        [
            (json!(1), json!(["3/6/0"])),
            (json!(5), json!(["1/6/0"])),
            (json!(6), json!(["1/6/0"])),
        ]
    );
    // Only the T2 read as on gets the night's values, without ExecuteIfOff.
    assert_eq!(
        tunings(&commands),
        [
            (
                json!(1),
                json!(3),
                json!(8),
                json!("MoveToLevel"),
                level(102)
            ),
            (
                json!(1),
                json!(3),
                json!(768),
                json!("MoveToColorTemperature"),
                mireds(333)
            ),
        ]
    );
    assert!(
        commands
            .lock()
            .unwrap()
            .iter()
            .all(|c| c["cluster_id"] != 6)
    );

    let (status, body) = call(&app, "GET", "/api/lights/schedule", None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let run = &body["runs"][0];
    assert_eq!(run["at"], "2026-10-05T23:00:00+09:00");
    assert_eq!(run["trigger"], "scheduled");
    assert_eq!((&run["level"], &run["kelvin"]), (&json!(102), &json!(3000)));
    assert_eq!(run["commands"], 2);
    assert_eq!(
        decisions(run),
        [
            (json!(1), json!(2), json!("no_response")),
            (json!(1), json!(3), json!("sent")),
            (json!(5), json!(1), json!("off")),
            (json!(6), json!(1), json!("off")),
            (json!(16), json!(1), json!("no_response")),
            (json!(30), json!(1), json!("unsupported")),
        ]
    );
    assert_eq!(run["lights"][1]["name"], "Aqara LED Bulb T2");
    assert_eq!(
        (&run["lights"][1]["level"], &run["lights"][1]["mireds"]),
        (&json!(102), &json!(333))
    );

    // Ten minutes later the night's values are unchanged: the T2 is neither read
    // nor written; the lights read as off are read again in case they came on.
    commands.lock().unwrap().clear();
    home.adjust(NIGHT + 600, "scheduled").await;
    assert_eq!(tunings(&commands), []);
    assert_eq!(
        reads(&commands),
        [(json!(5), json!(["1/6/0"])), (json!(6), json!(["1/6/0"]))]
    );
    let (_, body) = call(&app, "GET", "/api/lights/schedule", None).await;
    assert_eq!(body["runs"][0]["lights"][1]["decision"], "unchanged");
    assert_eq!(body["runs"][0]["commands"], 0);
}

/// `(cluster, value)` of each level and colour temperature sent `(node, endpoint)`.
fn values_sent(commands: &Arc<Mutex<Vec<Value>>>, node: u64, endpoint: u64) -> Vec<(Value, Value)> {
    tunings_of(commands, node, endpoint)
        .into_iter()
        .map(|(cluster, _, payload)| {
            let value = if cluster == 8 {
                payload["level"].clone()
            } else {
                payload["colorTemperatureMireds"].clone()
            };
            (cluster, value)
        })
        .collect()
}

#[tokio::test]
async fn a_light_no_longer_at_the_values_sent_is_sent_them_again_unless_manual() {
    let fake = Fake::default();
    let edits = fake.edits.clone();
    let (addr, commands, _) = fake_light_server(tuning_nodes(), fake).await;
    let (home, app, _) = auto_home(addr, None).await;
    home.adjust(NIGHT, "scheduled").await;
    for light in [(1, 3), (5, 1)] {
        assert_eq!(
            values_sent(&commands, light.0, light.1),
            [(json!(8), json!(102)), (json!(768), json!(333))]
        );
    }
    commands.lock().unwrap().clear();
    home.adjust(NIGHT, "scheduled").await;
    assert_eq!(tunings(&commands), []);

    // The Tapo is taken off the auto label: left to the user from now on.
    let (_, devices) = call(&app, "GET", "/api/devices", None).await;
    let tapo = devices
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["serial_number"] == TAPO)
        .unwrap()
        .clone();
    assert_eq!(assign(&app, &tapo, &[]).await.0, StatusCode::OK);
    // Both are switched off and on at the wall: back at full and cool.
    for (node, endpoint) in [(1, 3), (5, 1)] {
        let mut edits = edits.lock().unwrap();
        edits.push((
            node,
            if endpoint == 3 { "3/8/0" } else { "1/8/0" },
            json!(254),
        ));
        edits.push((
            node,
            if endpoint == 3 { "3/768/7" } else { "1/768/7" },
            json!(153),
        ));
    }
    commands.lock().unwrap().clear();
    home.adjust(NIGHT, "scheduled").await;
    assert_eq!(
        values_sent(&commands, 1, 3),
        [(json!(8), json!(102)), (json!(768), json!(333))]
    );
    assert_eq!(values_sent(&commands, 5, 1), []);
}

#[tokio::test]
async fn an_adjustment_is_not_held_up_by_lights_that_never_answer() {
    // The desk Tapo is on too; the T2 and the other Tapo that are on never answer a read.
    let mut nodes = tuning_nodes();
    nodes[2]["attributes"]["1/6/0"] = json!(true);
    let fake = Fake {
        silent_reads: vec![(1, 3), (5, 1)],
        ..Fake::default()
    };
    let (addr, commands, _) = fake_light_server(nodes, fake).await;
    let (home, app, _) = auto_home(addr, None).await;

    let started = tokio::time::Instant::now();
    home.adjust(NIGHT, "scheduled").await;
    // Each read waits at most a few seconds, all at once rather than one after another.
    assert!(
        started.elapsed() < Duration::from_secs(4),
        "{:?}",
        started.elapsed()
    );
    assert_eq!(
        sent_values(&commands),
        [
            (json!(6), json!(1), json!(102)),
            (json!(6), json!(1), json!(333))
        ]
    );
    let (_, body) = call(&app, "GET", "/api/lights/schedule", None).await;
    assert_eq!(
        decisions(&body["runs"][0]),
        [
            (json!(1), json!(2), json!("no_response")),
            (json!(1), json!(3), json!("no_response")),
            (json!(5), json!(1), json!("no_response")),
            (json!(6), json!(1), json!("sent")),
            (json!(16), json!(1), json!("no_response")),
            (json!(30), json!(1), json!("unsupported")),
        ]
    );
}

fn sent_values(commands: &Arc<Mutex<Vec<Value>>>) -> Vec<(Value, Value, Value)> {
    tunings(commands)
        .into_iter()
        .map(|(node, endpoint, _, _, payload)| {
            let value = if payload["level"].is_u64() {
                payload["level"].clone()
            } else {
                payload["colorTemperatureMireds"].clone()
            };
            (node, endpoint, value)
        })
        .collect()
}

#[tokio::test]
async fn labels_support_create_list_update_assign_and_delete() {
    let (app, sql) = ledger_app();
    let device = add_device(
        &app,
        &sql,
        json!({ "vendor": "Tapo", "serial_number": TAPO, "name": "ゲームPC" }),
    )
    .await;
    let device_uri = format!("/api/devices/{}", device["id"]);
    assert_eq!(device["labels"], json!([]));

    let (status, label) = call(
        &app,
        "POST",
        "/api/labels",
        Some(json!({ "name": " work ", "override_level": 254, "override_kelvin": 5000 })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{label}");
    let id = label["id"].clone();
    assert_eq!(
        label,
        json!({ "id": id, "name": "work", "auto": false, "override_level": 254,
                "override_kelvin": 5000, "on": null, "schedule": [], "device_count": 0,
                "boosted": false })
    );

    // Assigning and the device's view of it.
    let (status, assigned) = call(
        &app,
        "PATCH",
        &device_uri,
        Some(json!({ "label_ids": [id] })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{assigned}");
    assert_eq!(assigned["labels"], json!([{ "id": id, "name": "work" }]));
    let (_, labels) = call(&app, "GET", "/api/labels", None).await;
    assert_eq!(labels[0]["device_count"], 1);

    // Updating merges; null takes the override away.
    let uri = format!("/api/labels/{id}");
    let (status, label) = call(
        &app,
        "PATCH",
        &uri,
        Some(json!({ "override_level": null, "override_kelvin": null, "auto": true })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{label}");
    assert_eq!(
        (
            &label["name"],
            &label["auto"],
            &label["override_level"],
            &label["override_kelvin"]
        ),
        (&json!("work"), &json!(true), &Value::Null, &Value::Null)
    );
    assert_eq!(label["schedule"], json!([]));
    let (_, label) = call(&app, "PATCH", &uri, Some(json!({ "name": "ambient" }))).await;
    assert_eq!(label["auto"], json!(true));
    // Daily schedules are managed in the YAML configuration, not mutated via the label API.
    let (status, refused) = call(
        &app,
        "PATCH",
        &uri,
        Some(json!({ "schedule": [{ "time": "00:00", "on": true }] })),
    )
    .await;
    assert_eq!(
        (status, &refused["error"]),
        (StatusCode::BAD_REQUEST, &json!("invalid_label"))
    );

    // Deleting a label in use unassigns its devices.
    let (status, _) = call(&app, "DELETE", &uri, None).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (_, device) = call(&app, "GET", &device_uri, None).await;
    assert_eq!(device["labels"], json!([]));
    let (status, error) = call(&app, "DELETE", &uri, None).await;
    assert_eq!(
        (status, &error["error"]),
        (StatusCode::NOT_FOUND, &json!("label_not_found"))
    );
    let (_, labels) = call(&app, "GET", "/api/labels", None).await;
    assert_eq!(labels, json!([]));

    // Unassigning with an empty list.
    let (_, label) = call(&app, "POST", "/api/labels", Some(json!({ "name": "夜" }))).await;
    call(
        &app,
        "PATCH",
        &device_uri,
        Some(json!({ "label_ids": [label["id"]] })),
    )
    .await;
    let (status, device) = call(&app, "PATCH", &device_uri, Some(json!({ "label_ids": [] }))).await;
    assert_eq!((status, &device["labels"]), (StatusCode::OK, &json!([])));
}

#[tokio::test]
async fn label_traits_names_and_assignments_are_validated() {
    let (app, sql) = ledger_app();
    let device = add_device(
        &app,
        &sql,
        json!({ "vendor": "Tapo", "serial_number": TAPO }),
    )
    .await;
    let device_uri = format!("/api/devices/{}", device["id"]);
    let (_, label) = call(&app, "POST", "/api/labels", Some(json!({ "name": "game" }))).await;
    let uri = format!("/api/labels/{}", label["id"]);
    for bad in [
        json!({ "name": "x", "override_level": 0, "override_kelvin": 5000 }),
        json!({ "name": "x", "override_level": 255, "override_kelvin": 5000 }),
        json!({ "name": "x", "override_level": 254, "override_kelvin": 999 }),
        json!({ "name": "x", "override_level": 254, "override_kelvin": 10001 }),
        // Both or neither.
        json!({ "name": "x", "override_level": 254 }),
        json!({ "name": "x", "override_kelvin": 5000 }),
        // An override holds its lights out of the adjustment, so it is not also auto.
        json!({ "name": "x", "auto": true, "override_level": 254, "override_kelvin": 5000 }),
        json!({ "name": "x", "auto": "yes" }),
        json!({ "name": "x", "schedule": [{ "time": "24:00", "on": true }] }),
        json!({ "name": "x", "schedule": [{ "time": "5:00", "on": true }] }),
        json!({ "name": "x", "schedule": [{ "time": "05:60", "on": true }] }),
        json!({ "name": "x", "schedule": [{ "time": "05:00" }] }),
        json!({ "name": "x", "schedule": [{ "time": "05:00", "on": true }, { "time": "05:00", "on": false }] }),
        json!({ "name": "x", "schedule": { "time": "05:00", "on": true } }),
        // The values of each label and being dedicated are gone; the state is switched, not set.
        json!({ "name": "x", "night_level": 76 }),
        json!({ "name": "x", "dedicated": true }),
        json!({ "name": "x", "on": true }),
    ] {
        let (status, error) = call(&app, "POST", "/api/labels", Some(bad.clone())).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{bad}");
        assert_eq!(error["error"], "invalid_label", "{bad}");
    }
    for bad in [
        json!({}),
        json!({ "name": "  " }),
        json!({ "name": "あ".repeat(101) }),
    ] {
        let (status, error) = call(&app, "POST", "/api/labels", Some(bad.clone())).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{bad}");
        assert_eq!(error["error"], "invalid_label_name");
    }
    let (status, error) = call(&app, "POST", "/api/labels", Some(json!({ "name": "game" }))).await;
    assert_eq!(
        (status, &error["error"]),
        (StatusCode::CONFLICT, &json!("duplicate_label_name"))
    );
    let (status, _) = call(&app, "PATCH", &uri, Some(json!({ "override_level": 900 }))).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, error) = call(
        &app,
        "PATCH",
        &device_uri,
        Some(json!({ "label_ids": [999] })),
    )
    .await;
    assert_eq!(
        (status, &error["error"]),
        (StatusCode::NOT_FOUND, &json!("label_not_found"))
    );
    // An empty body does not remove the label.
    let (status, error) = call(&app, "PATCH", &device_uri, Some(json!({}))).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(error["error"], "invalid_device_update");
    for bad in [
        json!({ "min_kelvin": 3500 }),
        json!({ "label_id": label["id"] }),
        json!({ "label_ids": null }),
        json!({ "label_ids": label["id"] }),
        json!({ "label_ids": ["game"] }),
    ] {
        let (status, error) = call(&app, "PATCH", &device_uri, Some(bad.clone())).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{bad}");
        assert_eq!(error["error"], "invalid_device_update", "{bad}");
    }
    let (status, _) = call(
        &app,
        "PATCH",
        "/api/labels/999",
        Some(json!({ "name": "y" })),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

/// A label row: id, name, auto, override level and kelvin.
type LabelRow = (i64, String, bool, Option<u8>, Option<u16>);

/// Each device with the ids of its labels.
fn assignments(db: &rusqlite::Connection) -> Vec<(i64, Vec<i64>)> {
    db.prepare(
        "SELECT devices.id, json_group_array(label_id) FILTER (WHERE label_id IS NOT NULL)
         FROM devices LEFT JOIN device_labels ON device_id = devices.id
         GROUP BY devices.id ORDER BY devices.id",
    )
    .unwrap()
    .query_map([], |r| {
        let ids: String = r.get(1)?;
        let mut ids: Vec<i64> = serde_json::from_str(&ids).unwrap();
        ids.sort_unstable();
        Ok((r.get(0)?, ids))
    })
    .unwrap()
    .collect::<Result<_, _>>()
    .unwrap()
}

fn label_rows(db: &rusqlite::Connection) -> Vec<LabelRow> {
    db.prepare("SELECT id, name, auto, override_level, override_kelvin FROM labels ORDER BY id")
        .unwrap()
        .query_map([], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
        })
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
}

#[test]
fn opening_a_ledger_with_floors_moves_them_to_labels() {
    let scratch = Scratch::new("labels");
    let path = scratch.path().join("home-link.db");
    {
        // A version 2 ledger: three Tapo with 3500 K, one with 4000 K and a T2 without.
        let old = home_link::open_db(path.to_str().unwrap()).unwrap();
        old.execute_batch(
            "PRAGMA user_version = 0;
            DROP TABLE label_schedules;
            DROP TABLE device_labels;
            DROP TABLE devices;
            DROP TABLE labels;
            CREATE TABLE rooms (id INTEGER PRIMARY KEY, name TEXT NOT NULL UNIQUE);
            CREATE TABLE devices (
                id INTEGER PRIMARY KEY,
                room_id INTEGER NOT NULL REFERENCES rooms(id) ON DELETE RESTRICT,
                qr_payload TEXT UNIQUE,
                vendor TEXT,
                serial_number TEXT,
                mac TEXT UNIQUE,
                name TEXT NOT NULL DEFAULT '',
                created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%SZ', 'now')),
                min_kelvin INTEGER,
                UNIQUE (vendor, serial_number),
                CHECK (qr_payload IS NOT NULL OR serial_number IS NOT NULL)
            );
            PRAGMA user_version = 2;
            INSERT INTO rooms (name) VALUES ('リビング');
            INSERT INTO devices (id, room_id, vendor, serial_number, min_kelvin) VALUES
                (3, 1, 'Tapo', 'a', 3500), (4, 1, 'Tapo', 'b', 3500), (14, 1, 'Tapo', 'c', 3500),
                (15, 1, 'Tapo', 'd', 4000), (20, 1, 'Aqara', 't2', NULL);",
        )
        .unwrap();
    }
    for _ in 0..2 {
        let db = home_link::open_db(path.to_str().unwrap()).unwrap();
        // Each label became one that lights at the day's values, and every light the
        // schedule adjusted is under the new auto label.
        assert_eq!(
            label_rows(&db),
            [
                (1, "夜3500K".into(), false, Some(203), Some(5000)),
                (2, "夜4000K".into(), false, Some(203), Some(5000)),
                (3, "自動調光".into(), true, None, None),
            ]
        );
        assert_eq!(
            assignments(&db),
            [
                (3, vec![1, 3]),
                (4, vec![1, 3]),
                (14, vec![1, 3]),
                (15, vec![2, 3]),
                (20, vec![3])
            ]
        );
        let has_floor: bool = db
            .query_row(
                "SELECT EXISTS (SELECT 1 FROM pragma_table_info('devices') WHERE name = 'min_kelvin')",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert!(!has_floor);
    }
}

#[tokio::test]
async fn adjustment_is_off_until_configured() {
    let (addr, commands, _) = fake_light_server(tuning_nodes(), Fake::default()).await;
    let (home, app, _) =
        auto_home_with_config(addr, None, home_link::config::Config::default()).await;
    home.adjust(NIGHT, "scheduled").await;
    let (_, body) = call(&app, "GET", "/api/lights/schedule", None).await;
    assert_eq!(body["enabled"], false);
    assert_eq!(body["keyframes"], json!([]));
    assert_eq!(body["runs"][0]["commands"], 0);
    assert!(
        decisions(&body["runs"][0])
            .iter()
            .all(|(_, _, d)| d == "disabled")
    );
    assert!(commands.lock().unwrap().is_empty());
}

#[tokio::test]
#[allow(clippy::too_many_lines, reason = "one scenario, step after step")]
async fn an_auto_labels_off_stops_its_adjustment_until_it_is_on_across_restarts() {
    let fake = Fake {
        ignore_off: true,
        ..Fake::default()
    };
    let (addr, commands, _) = fake_light_server(tuning_nodes(), fake).await;
    let url = Some(format!("ws://{addr}/ws"));
    let scratch = Scratch::new("intent");
    let path = scratch.path().join("home-link.db");
    let db_path = path.to_str().unwrap();
    let ambient = {
        let home = home_link::Home::new(home_link::open_db(db_path).unwrap(), url.clone())
            .with_config(lights_config());
        let app = home.router();
        let sql = home_link::open_db(db_path).unwrap();
        let ambient = create_label(&app, json!({ "name": "ambient", "auto": true })).await;
        for (vendor, serial) in TUNING_LIGHTS {
            let device = add_device(
                &app,
                &sql,
                json!({ "vendor": vendor, "serial_number": serial }),
            )
            .await;
            assert_eq!(assign(&app, &device, &[&ambient]).await.0, StatusCode::OK);
        }
        let (status, body) = call(
            &app,
            "POST",
            &format!("/api/labels/{}/off", ambient["id"]),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(
            (&body["action"], &body["on"]),
            (&json!("off"), &json!(false))
        );
        commands.lock().unwrap().clear();
        home.adjust(NIGHT, "scheduled").await;
        ambient
    };
    // Lights on again by other means (1/3 and 5/1) are left alone too.
    assert_eq!(tunings(&commands), []);
    assert_eq!(reads(&commands), []);

    // A restart keeps the label off.
    let home = home_link::Home::new(home_link::open_db(db_path).unwrap(), url.clone())
        .with_config(lights_config());
    let app = home.router();
    // Every ten-minute run through the night and the next day sends nothing.
    for step in 1..=24 * 6 {
        home.adjust(NIGHT + 600 * step, "scheduled").await;
    }
    assert_eq!(tunings(&commands), []);
    assert_eq!(reads(&commands), []);
    let (_, body) = call(&app, "GET", "/api/lights/schedule", None).await;
    assert!(body.get("intent").is_none(), "{body}");
    assert_eq!(body["labels"][0]["on"], false);
    let run = &body["runs"][0];
    assert_eq!(run["at"], "2026-10-06T23:00:00+09:00");
    assert_eq!(run["commands"], 0);
    assert!(decisions(run).iter().all(|(_, _, d)| d == "all_off"));

    // Its on lights its lights at the current values and resumes the adjustment.
    commands.lock().unwrap().clear();
    let (status, body) = call(
        &app,
        "POST",
        &format!("/api/labels/{}/on", ambient["id"]),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!((&body["action"], &body["on"]), (&json!("on"), &json!(true)));
    let (_, body) = call(&app, "GET", "/api/lights/schedule", None).await;
    assert_eq!(body["runs"][0]["trigger"], "label_on");
    let tuned: Vec<_> = tunings(&commands)
        .into_iter()
        .map(|(node, endpoint, cluster, _, _)| (node, endpoint, cluster))
        .collect();
    assert_eq!(
        tuned,
        [
            (json!(1), json!(3), json!(8)),
            (json!(1), json!(3), json!(768)),
            (json!(5), json!(1), json!(8)),
            (json!(5), json!(1), json!(768)),
            (json!(6), json!(1), json!(8)),
            (json!(6), json!(1), json!(768)),
        ]
    );

    // "All off" and "all on", until the app moves to labels, do the same to every label.
    assert_eq!(
        call(&app, "POST", "/api/lights/off", None).await.0,
        StatusCode::OK
    );
    commands.lock().unwrap().clear();
    home.adjust(NIGHT + 600, "scheduled").await;
    assert_eq!(tunings(&commands), []);
    drop((home, app));
    let home = home_link::Home::new(home_link::open_db(db_path).unwrap(), url)
        .with_config(lights_config());
    let app = home.router();
    home.adjust(NIGHT + 1200, "scheduled").await;
    assert_eq!(tunings(&commands), []);
    assert_eq!(
        call(&app, "POST", "/api/lights/on", None).await.0,
        StatusCode::OK
    );
    let (_, body) = call(&app, "GET", "/api/lights/schedule", None).await;
    assert_eq!(body["runs"][0]["trigger"], "lights_on");
    assert_eq!(body["labels"][0]["on"], true);
    assert_eq!(tunings(&commands).len(), 6);
}

#[tokio::test]
async fn all_on_writes_the_current_values_to_lights_whose_on_is_reported_late() {
    // The T2 behind the bridge accepts On but is still reported off.
    let fake = Fake {
        late_on: vec![(1, 3)],
        ..Fake::default()
    };
    let (addr, commands, _) = fake_light_server(tuning_nodes(), fake).await;
    let (home, app, _) = auto_home(addr, None).await;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs()
        .cast_signed();
    // The current values were already sent while it was on.
    home.adjust(now, "scheduled").await;
    assert_eq!(
        call(&app, "POST", "/api/lights/off", None).await.0,
        StatusCode::OK
    );

    commands.lock().unwrap().clear();
    let (status, body) = call(&app, "POST", "/api/lights/on", None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["lights"][1]["result"], "switched");
    // Switched on in this request, it is not read again but written at once,
    // even if off, with the values sent before.
    assert!(!reads(&commands).contains(&(json!(1), json!(["3/6/0"]))));
    let (_, schedule) = call(&app, "GET", "/api/lights/schedule", None).await;
    let run = &schedule["runs"][0];
    assert_eq!(run["trigger"], "lights_on");
    assert_eq!(run["lights"][1]["decision"], "sent");
    let (level, mireds) = (&run["lights"][1]["level"], &run["lights"][1]["mireds"]);
    let t2: Vec<_> = tunings(&commands)
        .into_iter()
        .filter(|(node, endpoint, ..)| (node, endpoint) == (&json!(1), &json!(3)))
        .map(|(_, _, cluster, command, payload)| (cluster, command, payload))
        .collect();
    assert_eq!(
        t2,
        [
            (
                json!(8),
                json!("MoveToLevelWithOnOff"),
                json!({ "level": level, "transitionTime": 0, "optionsMask": 1, "optionsOverride": 1 })
            ),
            (
                json!(768),
                json!("MoveToColorTemperature"),
                json!({ "colorTemperatureMireds": mireds, "transitionTime": 0, "optionsMask": 1, "optionsOverride": 1 })
            ),
        ]
    );
}

/// 00:30 in Tokyo on 2026-10-06, before sunrise.
const AFTER_MIDNIGHT: i64 = NIGHT + 90 * 60;

#[tokio::test]
async fn after_midnight_the_schedule_and_all_on_write_half_the_night_level() {
    let (addr, commands, _) = fake_light_server(tuning_nodes(), Fake::default()).await;
    let (home, app, _) = auto_home(addr, Some(|| AFTER_MIDNIGHT)).await;

    home.adjust(AFTER_MIDNIGHT, "scheduled").await;
    // The lights read as on get half the night's level and its usual colour.
    let tuned: Vec<_> = tunings(&commands)
        .into_iter()
        .map(|(node, _, _, command, payload)| (node, command, payload))
        .collect();
    assert_eq!(
        tuned,
        [
            (json!(1), json!("MoveToLevel"), level(51)),
            (json!(1), json!("MoveToColorTemperature"), mireds(333)),
            (json!(5), json!("MoveToLevel"), level(51)),
            (json!(5), json!("MoveToColorTemperature"), mireds(333)),
        ]
    );
    let (_, body) = call(&app, "GET", "/api/lights/schedule", None).await;
    let run = &body["runs"][0];
    assert_eq!(run["at"], "2026-10-06T00:30:00+09:00");
    assert_eq!(run["level"], 51);
    assert_eq!(run["lights"][1]["target_level"], 51);

    // "All on" after midnight lights them at half the night's level too.
    commands.lock().unwrap().clear();
    assert_eq!(
        call(&app, "POST", "/api/lights/on", None).await.0,
        StatusCode::OK
    );
    let levels: Vec<_> = tunings(&commands)
        .into_iter()
        .filter(|(_, _, cluster, ..)| cluster == &json!(8))
        .map(|(node, _, _, command, payload)| (node, command, payload["level"].clone()))
        .collect();
    assert_eq!(
        levels,
        [
            (json!(1), json!("MoveToLevelWithOnOff"), json!(51)),
            (json!(5), json!("MoveToLevelWithOnOff"), json!(51)),
            (json!(6), json!("MoveToLevelWithOnOff"), json!(51)),
        ]
    );
    let (_, body) = call(&app, "GET", "/api/lights/schedule", None).await;
    assert_eq!(body["runs"][0]["trigger"], "lights_on");
    assert_eq!(body["runs"][0]["at"], "2026-10-06T00:30:00+09:00");
}

#[tokio::test]
async fn light_schedule_endpoint_is_read_only_and_reflects_config() {
    let app = app();
    let (status, body) = call(&app, "GET", "/api/lights/schedule", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["enabled"], false);
    assert_eq!(body["keyframes"], json!([]));
    assert!(body.get("intent").is_none(), "{body}");
    assert_eq!(body["runs"], json!([]));

    let (status, _) = call(
        &app,
        "PUT",
        "/api/lights/schedule",
        Some(json!({ "enabled": true })),
    )
    .await;
    assert_eq!(status, StatusCode::METHOD_NOT_ALLOWED);

    let configured = home_link::Home::new(home_link::open_db(":memory:").unwrap(), None)
        .with_config(lights_config())
        .router();
    let (status, body) = call(&configured, "GET", "/api/lights/schedule", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["enabled"], true);
    assert_eq!(body["keyframes"].as_array().unwrap().len(), 5);
}

/// How the fake matterjs-server answers `commission_with_code`.
#[derive(Clone)]
enum Commission {
    /// The node as matterjs-server returns it.
    Node(Value),
    /// An error with these details, as matterjs-server words a failed commissioning.
    Error(&'static str),
    /// An error with these details and matterjs-server's `reason` (1.5.0 and later).
    Failed(&'static str, &'static str),
    /// No answer at all.
    Silent,
}

/// Server info as matterjs-server greets a connection, with Bluetooth and a
/// Thread dataset set or not.
fn server_info(bluetooth: bool, thread: bool) -> Value {
    json!({ "fabric_id": 1, "schema_version": 13, "wifi_credentials_set": false,
            "thread_credentials_set": thread, "bluetooth_enabled": bluetooth })
}

/// Serves `info`, `set_wifi_credentials`, `commission_with_code` and
/// `read_attribute` the way matterjs-server does, recording every command.
async fn fake_commissioner(
    info: Value,
    commission: Commission,
    read: Value,
) -> (SocketAddr, Arc<Mutex<Vec<Value>>>) {
    let (addr, commands, _) = fake_matter(info, commission, read).await;
    (addr, commands)
}

/// `fake_commissioner` that also answers `get_nodes` with its nodes, which a
/// commissioned node joins; the test may change them.
async fn fake_matter(
    info: Value,
    commission: Commission,
    read: Value,
) -> (SocketAddr, Arc<Mutex<Vec<Value>>>, Arc<Mutex<Vec<Value>>>) {
    let nodes = Arc::new(Mutex::new(Vec::new()));
    let served = nodes.clone();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let commands = Arc::new(Mutex::new(Vec::new()));
    let seen = commands.clone();
    tokio::spawn(async move {
        loop {
            let (stream, _) = listener.accept().await.unwrap();
            let mut ws = tokio_tungstenite::accept_async(stream).await.unwrap();
            ws.send(Message::text(info.to_string())).await.unwrap();
            while let Some(Ok(Message::Text(text))) = ws.next().await {
                let command: Value = serde_json::from_str(&text).unwrap();
                seen.lock().unwrap().push(command.clone());
                let id = command["message_id"].clone();
                let reply = match (command["command"].as_str().unwrap(), &commission) {
                    ("set_wifi_credentials" | "remove_wifi_credentials", _) => {
                        json!({ "message_id": id, "result": {} })
                    }
                    ("get_nodes", _) => {
                        json!({ "message_id": id, "result": served.lock().unwrap().clone() })
                    }
                    ("commission_with_code", Commission::Node(node)) => {
                        served.lock().unwrap().push(node.clone());
                        let event = json!({ "event": "node_added", "data": node });
                        ws.send(Message::text(event.to_string())).await.unwrap();
                        json!({ "message_id": id, "result": node })
                    }
                    ("commission_with_code", Commission::Error(details)) => {
                        json!({ "message_id": id, "error_code": 1, "details": details })
                    }
                    ("commission_with_code", Commission::Failed(details, reason)) => {
                        json!({ "message_id": id, "error_code": 1, "details": details, "reason": reason })
                    }
                    ("commission_with_code", Commission::Silent) => continue,
                    ("read_attribute", _) => json!({ "message_id": id, "result": read }),
                    ("remove_node", _) => {
                        let node = &command["args"]["node_id"];
                        served.lock().unwrap().retain(|n| &n["node_id"] != node);
                        json!({ "message_id": id, "result": null })
                    }
                    (other, _) => panic!("unexpected command {other}"),
                };
                ws.send(Message::text(reply.to_string())).await.unwrap();
            }
        }
    });
    (addr, commands, nodes)
}

const PASSWORD: &str = "kakushi-pass-7f3a";

fn commission_body() -> Value {
    json!({ "qr_payload": QR, "name": "押入れ1" })
}

/// A Tapo bulb as matterjs-server returns it right after commissioning.
fn tapo_node() -> Value {
    json!({ "node_id": 17, "available": true, "attributes": {
        "0/40/1": "Tapo", "0/40/15": TAPO, "0/40/3": "Smart Bulb",
        "0/51/0": [{ "0": "wlan0", "4": "qrvM3e7/", "7": 1 }],
    }})
}

/// An app on `db` with "home-2g" saved as the Wi-Fi for devices.
fn commissioning_app(addr: SocketAddr, db: rusqlite::Connection) -> Router {
    db.execute(
        "INSERT INTO wifi_networks (ssid, password, for_devices) VALUES ('home-2g', ?1, 1)",
        [PASSWORD],
    )
    .unwrap();
    wifiless_app(addr, db)
}

fn wifiless_app(addr: SocketAddr, db: rusqlite::Connection) -> Router {
    home_link::Home::new(db, Some(format!("ws://{addr}/ws")))
        .with_commission_timeout(std::time::Duration::from_millis(500))
        .router()
}

const IOT_PASSWORD: &str = "iot-himitsu-91c2";

#[tokio::test]
async fn wifi_networks_are_saved_listed_chosen_and_deleted_without_their_passwords() {
    let (logs, _guard) = capture_logs();
    let app = app();
    let (status, list) = call(&app, "GET", "/api/wifi", None).await;
    assert_eq!((status, list), (StatusCode::OK, json!([])));

    // The first network saved is the one handed to devices.
    let (status, home) = call(
        &app,
        "POST",
        "/api/wifi",
        Some(json!({ "ssid": "home-2g", "password": PASSWORD })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{home}");
    assert_eq!(
        (&home["ssid"], &home["for_devices"]),
        (&json!("home-2g"), &json!(true))
    );
    let (status, iot) = call(
        &app,
        "POST",
        "/api/wifi",
        Some(json!({ "ssid": "iot-2g", "password": IOT_PASSWORD })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{iot}");
    assert_eq!(iot["for_devices"], false);
    let ids = |list: &Value| -> Vec<(Value, Value)> {
        list.as_array()
            .unwrap()
            .iter()
            .map(|w| (w["ssid"].clone(), w["for_devices"].clone()))
            .collect()
    };

    let uri = format!("/api/wifi/{}", iot["id"]);
    let (status, chosen) = call(
        &app,
        "PUT",
        "/api/wifi/devices",
        Some(json!({ "id": iot["id"] })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{chosen}");
    assert_eq!(chosen["for_devices"], true);
    let (_, list) = call(&app, "GET", "/api/wifi", None).await;
    assert_eq!(
        ids(&list),
        [
            (json!("home-2g"), json!(false)),
            (json!("iot-2g"), json!(true))
        ]
    );

    // The same name replaces the password in place and keeps the choice.
    let (status, again) = call(
        &app,
        "POST",
        "/api/wifi",
        Some(json!({ "ssid": "home-2g", "password": "kawatta-pass-55" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{again}");
    assert_eq!(
        (&again["id"], &again["for_devices"]),
        (&home["id"], &json!(false))
    );
    let (_, list) = call(&app, "GET", "/api/wifi", None).await;
    assert_eq!(list.as_array().unwrap().len(), 2);

    for body in [
        json!({ "ssid": "", "password": PASSWORD }),
        json!({ "ssid": "x".repeat(33), "password": PASSWORD }),
        json!({ "ssid": "home-2g", "password": "" }),
        json!({ "ssid": "home-2g", "password": "x".repeat(65) }),
    ] {
        let (status, error) = call(&app, "POST", "/api/wifi", Some(body)).await;
        assert_eq!(
            (status, error["error"].as_str().unwrap()),
            (StatusCode::BAD_REQUEST, "invalid_wifi")
        );
    }
    for (method, uri, body) in [
        ("PUT", "/api/wifi/devices", Some(json!({ "id": 999 }))),
        ("DELETE", "/api/wifi/999", None),
    ] {
        let (status, error) = call(&app, method, uri, body).await;
        assert_eq!(
            (status, error["error"].as_str().unwrap()),
            (StatusCode::NOT_FOUND, "wifi_not_found")
        );
    }

    // Deleting the network for devices hands devices the one left.
    let (status, _) = call(&app, "DELETE", &uri, None).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (_, list) = call(&app, "GET", "/api/wifi", None).await;
    assert_eq!(ids(&list), [(json!("home-2g"), json!(true))]);

    let logs = String::from_utf8(logs.lock().unwrap().clone()).unwrap();
    assert!(logs.contains("/api/wifi"), "logs were not captured: {logs}");
    for secret in [PASSWORD, IOT_PASSWORD, "kawatta-pass-55"] {
        assert!(!list.to_string().contains(secret));
        assert!(!home.to_string().contains(secret) && !again.to_string().contains(secret));
        assert!(!logs.contains(secret), "password in logs: {logs}");
    }
}

#[tokio::test]
async fn commissioning_hands_over_the_wifi_for_devices_then_registers_the_new_node() {
    let (logs, _guard) = capture_logs();
    let (addr, commands) = fake_commissioner(
        server_info(true, false),
        Commission::Node(tapo_node()),
        json!({}),
    )
    .await;
    let app = wifiless_app(addr, home_link::open_db(":memory:").unwrap());
    for (ssid, password) in [("home-2g", PASSWORD), ("iot-2g", IOT_PASSWORD)] {
        let body = json!({ "ssid": ssid, "password": password, "for_devices": true });
        let (status, _) = call(&app, "POST", "/api/wifi", Some(body)).await;
        assert_eq!(status, StatusCode::CREATED);
    }

    // The phone sends no Wi-Fi; any it sends is ignored.
    let mut body = commission_body();
    body["wifi_ssid"] = json!("phone-wifi");
    body["wifi_password"] = json!("phone-pass-0000");
    let (status, body) = call(&app, "POST", "/api/commission", Some(body)).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert_eq!(body["node_id"], 17);
    assert_eq!(body["registered"], true);
    let device = &body["device"];
    assert_eq!(
        (
            &device["name"],
            &device["vendor"],
            &device["serial_number"],
            &device["mac"]
        ),
        (
            &json!("押入れ1"),
            &json!("Tapo"),
            &json!(TAPO),
            &json!(TAPO)
        )
    );
    let commands = sent(&commands);
    assert_eq!(
        commands
            .iter()
            .map(|c| c["command"].clone())
            .collect::<Vec<_>>(),
        [
            json!("set_wifi_credentials"),
            json!("commission_with_code"),
            json!("remove_wifi_credentials")
        ]
    );
    assert_eq!(
        commands[0]["args"],
        json!({ "ssid": "iot-2g", "credentials": IOT_PASSWORD })
    );
    assert_eq!(
        commands[1]["args"],
        json!({ "code": QR, "network_only": false })
    );

    let id = device["id"].as_i64().unwrap();
    let (_, stored) = call(&app, "GET", &format!("/api/devices/{id}"), None).await;
    assert_eq!(stored["qr_payload"], QR);
    let (_, all) = call(&app, "GET", "/api/devices", None).await;
    let logs = String::from_utf8(logs.lock().unwrap().clone()).unwrap();
    assert!(
        logs.contains("device commissioned"),
        "logs were not captured: {logs}"
    );
    for secret in [PASSWORD, IOT_PASSWORD] {
        assert!(!body.to_string().contains(secret));
        assert!(!all.to_string().contains(secret));
        assert!(!logs.contains(secret), "password in logs: {logs}");
    }
}

#[tokio::test]
async fn commissioning_onto_wifi_needs_a_wifi_for_devices() {
    let (addr, commands) = fake_commissioner(
        server_info(true, false),
        Commission::Node(tapo_node()),
        json!({}),
    )
    .await;
    let app = wifiless_app(addr, home_link::open_db(":memory:").unwrap());
    let (status, error) = call(&app, "POST", "/api/commission", Some(commission_body())).await;
    assert_eq!(
        (status, error["error"].as_str().unwrap()),
        (StatusCode::CONFLICT, "wifi_not_set")
    );
    assert_eq!(commands.lock().unwrap().len(), 0);
}

#[tokio::test]
async fn commissioning_reads_identifiers_missing_from_the_new_node() {
    let node = json!({ "node_id": 18, "attributes": {} });
    let read = json!({ "0/40/1": "Uascent", "0/40/15": "U2025", "0/51/0": [] });
    let (addr, commands) =
        fake_commissioner(server_info(true, false), Commission::Node(node), read).await;
    let app = commissioning_app(addr, home_link::open_db(":memory:").unwrap());
    let body = json!({ "manual_code": "3497-011-2332" });
    let (status, body) = call(&app, "POST", "/api/commission", Some(body)).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert_eq!(body["device"]["vendor"], "Uascent");
    assert_eq!(body["device"]["serial_number"], "U2025");
    assert_eq!(body["device"]["mac"], Value::Null);
    assert_eq!(body["device"]["name"], "");
    let commands = commands.lock().unwrap().clone();
    assert_eq!(commands[1]["args"]["code"], MANUAL);
    assert_eq!(
        commands[2]["args"],
        json!({ "node_id": 18, "attribute_path": ["0/40/1", "0/40/15", "0/51/0"] })
    );
}

#[tokio::test]
async fn commissioning_failures_are_told_apart_and_register_nothing() {
    let cases = [
        (
            Commission::Error(
                "Commission failed: commissioning discovery failed: No commissionable device was discovered",
            ),
            StatusCode::UNPROCESSABLE_ENTITY,
            "device_not_found",
        ),
        (
            Commission::Error(
                "Commission failed: commissioning discovery failed: No device could be commissioned (1 of 1 started attempt(s) failed, 1 discovered)",
            ),
            StatusCode::UNPROCESSABLE_ENTITY,
            "wrong_code",
        ),
        (
            Commission::Error(
                "Commission failed: Commissionee failed to connect to WiFi network \"home-2g\": AuthFail",
            ),
            StatusCode::UNPROCESSABLE_ENTITY,
            "wifi_failed",
        ),
        (
            Commission::Error(
                "Commission failed: Commissioning time exceeds the maximum timeframe of 300s",
            ),
            StatusCode::GATEWAY_TIMEOUT,
            "commission_timeout",
        ),
        (
            Commission::Silent,
            StatusCode::GATEWAY_TIMEOUT,
            "commission_timeout",
        ),
        (
            Commission::Error(
                "Commission failed: Commission error: This device is already commissioned into this fabric.",
            ),
            StatusCode::UNPROCESSABLE_ENTITY,
            "commission_failed",
        ),
        // 2026-10-20: the bulb stopped answering after PASE and Bluetooth dropped.
        (
            Commission::Error(
                "Commission failed: commissioning discovery failed: No device could be commissioned (1 of 1 started attempt(s) failed, 1 discovered): Operation aborted",
            ),
            StatusCode::UNPROCESSABLE_ENTITY,
            "commission_failed",
        ),
        // matterjs-server 1.5.0 names the cause in `reason`, which outweighs the words.
        (
            Commission::Failed(
                "Commission failed: commissioning discovery failed: No device could be commissioned (1 of 1 started attempt(s) failed, 1 discovered): Operation aborted",
                "other",
            ),
            StatusCode::UNPROCESSABLE_ENTITY,
            "commission_failed",
        ),
        (
            Commission::Failed(
                "The pairing code does not match the device. Check the code and commission again.",
                "passcode-mismatch",
            ),
            StatusCode::UNPROCESSABLE_ENTITY,
            "wrong_code",
        ),
        (
            Commission::Failed("Commission failed: Discovery failed", "not-discovered"),
            StatusCode::UNPROCESSABLE_ENTITY,
            "device_not_found",
        ),
        (
            Commission::Failed("Commission failed: Operation timed out", "timeout"),
            StatusCode::GATEWAY_TIMEOUT,
            "commission_timeout",
        ),
        (
            Commission::Failed(
                "Commission failed: Commissionee failed to connect to WiFi network \"home-2g\": AuthFail",
                "other",
            ),
            StatusCode::UNPROCESSABLE_ENTITY,
            "wifi_failed",
        ),
    ];
    for (commission, status, code) in cases {
        let (addr, _) = fake_commissioner(server_info(true, false), commission, json!({})).await;
        let app = commissioning_app(addr, home_link::open_db(":memory:").unwrap());
        let (got, error) = call(&app, "POST", "/api/commission", Some(commission_body())).await;
        assert_eq!(
            (got, error["error"].as_str().unwrap()),
            (status, code),
            "{error}"
        );
        assert!(!error.to_string().contains(PASSWORD));
        let (_, devices) = call(&app, "GET", "/api/devices", None).await;
        assert_eq!(devices, json!([]), "{code}");
    }
}

#[tokio::test]
async fn commissioning_a_device_already_in_the_ledger_keeps_one_entry() {
    let (addr, _) = fake_commissioner(
        server_info(true, false),
        Commission::Node(tapo_node()),
        json!({}),
    )
    .await;
    let (db, sql) = ledger();
    let app = commissioning_app(addr, db);
    // Recorded by its code before, without identifiers.
    let old = add_device(
        &app,
        &sql,
        json!({ "manual_code": MANUAL, "name": "読書灯" }),
    )
    .await;

    let (status, body) = call(&app, "POST", "/api/commission", Some(commission_body())).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["registered"], false);
    assert_eq!(body["device"]["id"], old["id"]);
    assert_eq!(body["device"]["name"], "読書灯");
    // The entry gains the identifiers it lacked.
    assert_eq!(body["device"]["serial_number"], TAPO);
    assert_eq!(body["device"]["mac"], TAPO);
    let (_, devices) = call(&app, "GET", "/api/devices", None).await;
    assert_eq!(devices.as_array().unwrap().len(), 1);

    // Again, now found by its identifiers.
    let (status, body) = call(&app, "POST", "/api/commission", Some(commission_body())).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["device"]["id"], old["id"]);
}

#[tokio::test]
async fn commissioning_checks_its_input_before_reaching_the_matter_server() {
    let (addr, commands) = fake_commissioner(
        server_info(true, false),
        Commission::Node(tapo_node()),
        json!({}),
    )
    .await;
    let app = commissioning_app(addr, home_link::open_db(":memory:").unwrap());
    let with = |field: &str, value: Value| {
        let mut body = commission_body();
        body[field] = value;
        body
    };
    let cases = [
        (
            with("qr_payload", json!("https://example.com")),
            StatusCode::BAD_REQUEST,
            "invalid_qr_payload",
        ),
        (
            with("qr_payload", Value::Null),
            StatusCode::BAD_REQUEST,
            "missing_setup_code",
        ),
        // A manual code is not accepted as a QR payload.
        (
            with("qr_payload", json!(MANUAL)),
            StatusCode::BAD_REQUEST,
            "invalid_qr_payload",
        ),
        (
            json!({ "manual_code": "34970112331", "name": "押入れ1" }),
            StatusCode::BAD_REQUEST,
            "invalid_manual_code",
        ),
        (
            with("manual_code", json!(MANUAL)),
            StatusCode::BAD_REQUEST,
            "missing_setup_code",
        ),
        (
            with("name", json!("x".repeat(101))),
            StatusCode::BAD_REQUEST,
            "invalid_device_name",
        ),
    ];
    for (body, status, code) in cases {
        let (got, error) = call(&app, "POST", "/api/commission", Some(body)).await;
        assert_eq!(
            (got, error["error"].as_str().unwrap()),
            (status, code),
            "{error}"
        );
    }
    assert_eq!(commands.lock().unwrap().len(), 0);
}

#[tokio::test]
async fn commissioning_needs_a_matter_server_with_bluetooth() {
    let (addr, commands) = fake_commissioner(
        server_info(false, true),
        Commission::Node(tapo_node()),
        json!({}),
    )
    .await;
    let ble_off = commissioning_app(addr, home_link::open_db(":memory:").unwrap());
    let (status, error) = call(&ble_off, "POST", "/api/commission", Some(commission_body())).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(error["error"], "bluetooth_unavailable");
    assert_eq!(commands.lock().unwrap().len(), 0);

    let unset = app();
    let (status, error) = call(&unset, "POST", "/api/commission", Some(commission_body())).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(error["error"], "matter_server_not_configured");

    let closed = TcpListener::bind("127.0.0.1:0")
        .await
        .unwrap()
        .local_addr()
        .unwrap();
    let app = commissioning_app(closed, home_link::open_db(":memory:").unwrap());
    let (status, error) = call(&app, "POST", "/api/commission", Some(commission_body())).await;
    assert_eq!(status, StatusCode::BAD_GATEWAY);
    assert_eq!(error["error"], "matter_server_unreachable");
}

/// A T2 bulb as matterjs-server returns it after commissioning onto Thread.
fn t2_node() -> Value {
    json!({ "node_id": 21, "available": true, "attributes": {
        "0/40/1": "Aqara", "0/40/15": "T2-0001", "0/40/3": "Light Bulb T2",
        "0/51/0": [{ "0": "thread0", "4": "AAECAwQFBgc=", "7": 4 }],
    }})
}

fn thread_body() -> Value {
    json!({ "network": "thread", "manual_code": MANUAL, "name": "寝室T2" })
}

#[tokio::test]
async fn thread_commissioning_uses_the_stored_dataset_and_registers_the_node() {
    let (addr, commands) = fake_commissioner(
        server_info(true, true),
        Commission::Node(t2_node()),
        json!({}),
    )
    .await;
    let app = commissioning_app(addr, home_link::open_db(":memory:").unwrap());

    let (status, body) = call(&app, "POST", "/api/commission", Some(thread_body())).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert_eq!(body["node_id"], 21);
    let device = &body["device"];
    assert_eq!(
        (
            &device["name"],
            &device["vendor"],
            &device["serial_number"],
            &device["mac"]
        ),
        (
            &json!("寝室T2"),
            &json!("Aqara"),
            &json!("T2-0001"),
            &Value::Null
        )
    );
    // No Wi-Fi is handed over: matterjs-server commissions with its own dataset.
    let commands = sent(&commands);
    assert_eq!(
        commands.iter().map(|c| &c["command"]).collect::<Vec<_>>(),
        ["commission_with_code", "remove_wifi_credentials"]
    );
    assert_eq!(
        commands[0]["args"],
        json!({ "code": MANUAL, "network_only": false })
    );
}

#[tokio::test]
async fn thread_commissioning_is_refused_until_the_thread_network_is_ready() {
    let (addr, commands) = fake_commissioner(
        server_info(true, false),
        Commission::Node(t2_node()),
        json!({}),
    )
    .await;
    let app = commissioning_app(addr, home_link::open_db(":memory:").unwrap());
    let (status, error) = call(&app, "POST", "/api/commission", Some(thread_body())).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(error["error"], "thread_not_ready");
    assert_eq!(error["message"], "Thread網が未準備です");
    assert_eq!(commands.lock().unwrap().len(), 0);
    let (_, devices) = call(&app, "GET", "/api/devices", None).await;
    assert_eq!(devices, json!([]));
}

#[tokio::test]
async fn thread_commissioning_checks_the_network_and_ignores_wifi_fields() {
    let (addr, commands) = fake_commissioner(
        server_info(true, true),
        Commission::Node(t2_node()),
        json!({}),
    )
    .await;
    let app = commissioning_app(addr, home_link::open_db(":memory:").unwrap());
    let mut body = thread_body();
    body["network"] = json!("zigbee");
    let (status, error) = call(&app, "POST", "/api/commission", Some(body)).await;
    assert_eq!(
        (status, error["error"].as_str().unwrap()),
        (StatusCode::BAD_REQUEST, "invalid_network")
    );
    assert_eq!(commands.lock().unwrap().len(), 0);

    // Wi-Fi stays the default and needs a Wi-Fi for devices.
    let app = wifiless_app(addr, home_link::open_db(":memory:").unwrap());
    let mut body = thread_body();
    body.as_object_mut().unwrap().remove("network");
    let (status, error) = call(&app, "POST", "/api/commission", Some(body)).await;
    assert_eq!(
        (status, error["error"].as_str().unwrap()),
        (StatusCode::CONFLICT, "wifi_not_set")
    );
}

#[tokio::test]
async fn thread_failures_are_told_apart() {
    let (addr, _) = fake_commissioner(
        server_info(true, true),
        Commission::Error("Commission failed: Commissionee failed to connect to Thread network \"home\": NetworkNotFound"),
        json!({}),
    )
    .await;
    let app = commissioning_app(addr, home_link::open_db(":memory:").unwrap());
    let (status, error) = call(&app, "POST", "/api/commission", Some(thread_body())).await;
    assert_eq!(
        (status, error["error"].as_str().unwrap()),
        (StatusCode::UNPROCESSABLE_ENTITY, "thread_failed")
    );
}

#[tokio::test]
async fn thread_readiness_follows_the_matter_server() {
    for thread in [true, false] {
        let (addr, commands) =
            fake_commissioner(server_info(true, thread), Commission::Silent, json!({})).await;
        let app = commissioning_app(addr, home_link::open_db(":memory:").unwrap());
        let (status, body) = call(&app, "GET", "/api/thread", None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body, json!({ "ready": thread }));
        assert_eq!(commands.lock().unwrap().len(), 0);
    }
    let (status, error) = call(&app(), "GET", "/api/thread", None).await;
    assert_eq!(
        (status, error["error"].as_str().unwrap()),
        (
            StatusCode::SERVICE_UNAVAILABLE,
            "matter_server_not_configured"
        )
    );
    let closed = TcpListener::bind("127.0.0.1:0")
        .await
        .unwrap()
        .local_addr()
        .unwrap();
    let app = commissioning_app(closed, home_link::open_db(":memory:").unwrap());
    let (status, error) = call(&app, "GET", "/api/thread", None).await;
    assert_eq!(
        (status, error["error"].as_str().unwrap()),
        (StatusCode::BAD_GATEWAY, "matter_server_unreachable")
    );
}

// Three made-up devices of the test vendor 0xFFF1, products 0x8001 to 0x8003.
const QRS: [&str; 3] = [
    "MT:-24J042C00PE0648G00",
    "MT:06PS042C00GV0648G00",
    "MT:2980142C007A1648G00",
];

async fn scan(app: &Router, body: Value) -> (StatusCode, Value) {
    call(app, "POST", "/api/devices", Some(body)).await
}

async fn connect(app: &Router, id: &Value) -> (StatusCode, Value) {
    call(app, "POST", &format!("/api/devices/{id}/commission"), None).await
}

fn states(list: &Value) -> Vec<Value> {
    list.as_array()
        .unwrap()
        .iter()
        .map(|d| d["state"].clone())
        .collect()
}

/// The commands sent to matterjs-server but reading its nodes.
fn sent(commands: &Arc<Mutex<Vec<Value>>>) -> Vec<Value> {
    commands
        .lock()
        .unwrap()
        .iter()
        .filter(|c| c["command"] != "get_nodes")
        .cloned()
        .collect()
}

#[tokio::test]
async fn a_code_alone_enters_the_ledger_once() {
    let (addr, commands, _) =
        fake_matter(server_info(true, false), Commission::Silent, json!({})).await;
    let app = wifiless_app(addr, home_link::open_db(":memory:").unwrap());

    let (status, body) = scan(&app, json!({ "qr_payload": QRS[0] })).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert_eq!(body["registered"], true);
    let device = &body["device"];
    assert_eq!(
        (
            &device["name"],
            &device["state"],
            &device["vendor_id"],
            &device["product_id"],
        ),
        (
            &json!(""),
            &json!("unconnected"),
            &json!(0xFFF1),
            &json!(0x8001),
        )
    );
    let (status, again) = scan(&app, json!({ "qr_payload": format!(" {} ", QRS[0]) })).await;
    assert_eq!(status, StatusCode::OK, "{again}");
    assert_eq!(
        (&again["registered"], &again["device"]["id"]),
        (&json!(false), &device["id"])
    );

    // A manual code carries no vendor or product; the device's QR upgrades it and adds them.
    let (status, manual) = scan(&app, json!({ "manual_code": "3497-0112-332" })).await;
    assert_eq!(status, StatusCode::CREATED, "{manual}");
    assert_eq!(
        (
            &manual["device"]["vendor_id"],
            &manual["device"]["product_id"]
        ),
        (&Value::Null, &Value::Null)
    );
    let (status, qr) = scan(&app, json!({ "qr_payload": QR })).await;
    assert_eq!(status, StatusCode::OK, "{qr}");
    assert_eq!(qr["device"]["id"], manual["device"]["id"]);
    assert_eq!(
        (&qr["device"]["vendor_id"], &qr["device"]["product_id"]),
        (&json!(0xFFF1), &json!(0x8000))
    );
    let (_, list) = call(&app, "GET", "/api/devices", None).await;
    assert_eq!(list.as_array().unwrap().len(), 2);
    assert!(!list.to_string().contains("042C00"), "{list}");
    let id = manual["device"]["id"].as_i64().unwrap();
    let (_, stored) = call(&app, "GET", &format!("/api/devices/{id}"), None).await;
    assert_eq!(stored["qr_payload"], QR);
    assert!(stored.get("manual_code").is_none());

    for (body, code) in [
        (json!({}), "missing_setup_code"),
        (
            json!({ "qr_payload": "https://example.com" }),
            "invalid_qr_payload",
        ),
        (
            json!({ "manual_code": "34970112331" }),
            "invalid_manual_code",
        ),
    ] {
        let (status, error) = scan(&app, body).await;
        assert_eq!(
            (status, error["error"].as_str().unwrap()),
            (StatusCode::BAD_REQUEST, code)
        );
    }
    // Recording only reads matterjs-server's nodes.
    assert_eq!(sent(&commands), Vec::<Value>::new());
}

#[tokio::test]
async fn three_codes_scanned_first_then_connecting_one_connects_only_that_row() {
    let (logs, _guard) = capture_logs();
    let (addr, commands, nodes) = fake_matter(
        server_info(true, false),
        Commission::Node(tapo_node()),
        json!({}),
    )
    .await;
    let app = commissioning_app(addr, home_link::open_db(":memory:").unwrap());
    let mut ids = Vec::new();
    for qr in QRS {
        let (status, body) = scan(&app, json!({ "qr_payload": qr })).await;
        assert_eq!(status, StatusCode::CREATED, "{body}");
        ids.push(body["device"]["id"].clone());
    }
    let (_, list) = call(&app, "GET", "/api/devices", None).await;
    assert_eq!(states(&list), vec![json!("unconnected"); 3]);
    // Devices never connected are not lights gone missing.
    let (status, lights) = call(&app, "GET", "/api/lights", None).await;
    assert_eq!(status, StatusCode::OK, "{lights}");
    assert_eq!(lights["missing"], 0);

    let (status, body) = connect(&app, &ids[1]).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["node_id"], 17);
    let device = &body["device"];
    assert_eq!(
        (
            &device["id"],
            &device["state"],
            &device["vendor"],
            &device["serial_number"],
            &device["mac"],
            &device["product_name"],
        ),
        (
            &ids[1],
            &json!("connected"),
            &json!("Tapo"),
            &json!(TAPO),
            &json!(TAPO),
            &json!("Smart Bulb"),
        )
    );
    let commands = sent(&commands);
    assert_eq!(
        commands.iter().map(|c| &c["command"]).collect::<Vec<_>>(),
        [
            "set_wifi_credentials",
            "commission_with_code",
            "remove_wifi_credentials"
        ]
    );
    assert_eq!(
        commands[0]["args"],
        json!({ "ssid": "home-2g", "credentials": PASSWORD })
    );
    assert_eq!(
        commands[1]["args"],
        json!({ "code": QRS[1], "network_only": false })
    );
    let (_, list) = call(&app, "GET", "/api/devices", None).await;
    assert_eq!(
        states(&list),
        [
            json!("unconnected"),
            json!("connected"),
            json!("unconnected")
        ]
    );

    // The state follows matterjs-server's nodes.
    let uri = format!("/api/devices/{}", ids[1]);
    nodes.lock().unwrap()[0]["available"] = json!(false);
    let (_, device) = call(&app, "GET", &uri, None).await;
    assert_eq!(device["state"], "no_response");
    nodes.lock().unwrap().clear();
    let (_, device) = call(&app, "GET", &uri, None).await;
    assert_eq!(
        (&device["state"], &device["product_name"]),
        (&json!("unconnected"), &Value::Null)
    );
    assert_eq!(
        (&device["left_fabric"], &device["left_at"]),
        (&json!(true), &Value::Null),
        "once connected, no longer served: {device}"
    );
    let (_, lights) = call(&app, "GET", "/api/lights", None).await;
    assert_eq!(lights["missing"], 1);
    assert_eq!(lights["missing_devices"][0]["state"], "left_fabric");
    let (_, list) = call(&app, "GET", "/api/devices", None).await;
    assert_eq!(
        list.as_array()
            .unwrap()
            .iter()
            .map(|d| d["left_fabric"].clone())
            .collect::<Vec<_>>(),
        [json!(false), json!(true), json!(false)],
        "never connected is not left"
    );

    let logs = String::from_utf8(logs.lock().unwrap().clone()).unwrap();
    assert!(logs.contains("device commissioned"), "{logs}");
    for text in [body.to_string(), list.to_string(), logs] {
        assert!(!text.contains(PASSWORD), "{text}");
    }
}

#[tokio::test]
async fn connecting_a_row_without_a_saved_wifi_leaves_the_network_to_the_device() {
    let (addr, commands, _) = fake_matter(
        server_info(true, true),
        Commission::Node(t2_node()),
        json!({}),
    )
    .await;
    let app = wifiless_app(addr, home_link::open_db(":memory:").unwrap());
    let (_, body) = scan(&app, json!({ "manual_code": MANUAL })).await;
    let (status, body) = connect(&app, &body["device"]["id"]).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        (
            &body["device"]["serial_number"],
            &body["device"]["mac"],
            &body["device"]["state"]
        ),
        (&json!("T2-0001"), &Value::Null, &json!("connected"))
    );
    assert_eq!(
        sent(&commands),
        [
            json!({ "message_id": "commission", "command": "commission_with_code",
                 "args": { "code": MANUAL, "network_only": false } }),
            json!({ "message_id": "forget", "command": "remove_wifi_credentials" })
        ]
    );
}

#[tokio::test]
async fn connecting_a_row_tells_failures_apart_and_leaves_it_unconnected() {
    let cases = [
        (
            Commission::Error(
                "Commission failed: commissioning discovery failed: No commissionable device was discovered",
            ),
            StatusCode::UNPROCESSABLE_ENTITY,
            "device_not_found",
        ),
        (
            Commission::Error(
                "Commission failed: commissioning discovery failed: No device could be commissioned (1 of 1 started attempt(s) failed, 1 discovered)",
            ),
            StatusCode::UNPROCESSABLE_ENTITY,
            "wrong_code",
        ),
        (
            Commission::Error(
                "Commission failed: Commissionee failed to connect to WiFi network \"home-2g\": AuthFail",
            ),
            StatusCode::UNPROCESSABLE_ENTITY,
            "wifi_failed",
        ),
        (
            Commission::Error(
                "Commission failed: Commissionee failed to connect to Thread network \"home\": NetworkNotFound",
            ),
            StatusCode::UNPROCESSABLE_ENTITY,
            "thread_failed",
        ),
        (
            Commission::Silent,
            StatusCode::GATEWAY_TIMEOUT,
            "commission_timeout",
        ),
        (
            Commission::Error(
                "Commission failed: commissioning discovery failed: No device could be commissioned (1 of 1 started attempt(s) failed, 1 discovered)\nCause #0: [ble] No connected BLE proxy client owns peripheral 00:00:5E:00:53:01",
            ),
            StatusCode::UNPROCESSABLE_ENTITY,
            "commission_failed",
        ),
    ];
    for (commission, status, code) in cases {
        let (addr, _, _) = fake_matter(server_info(true, false), commission, json!({})).await;
        let app = commissioning_app(addr, home_link::open_db(":memory:").unwrap());
        let (_, body) = scan(&app, json!({ "qr_payload": QR })).await;
        let id = &body["device"]["id"];
        let (got, error) = connect(&app, id).await;
        assert_eq!(
            (got, error["error"].as_str().unwrap()),
            (status, code),
            "{error}"
        );
        assert!(!error.to_string().contains(PASSWORD));
        let (_, device) = call(&app, "GET", &format!("/api/devices/{id}"), None).await;
        assert_eq!(
            (&device["serial_number"], &device["state"]),
            (&Value::Null, &json!("unconnected")),
            "{code}"
        );
    }

    let (addr, commands, _) = fake_matter(
        server_info(false, false),
        Commission::Node(tapo_node()),
        json!({}),
    )
    .await;
    let app = commissioning_app(addr, home_link::open_db(":memory:").unwrap());
    let (_, body) = scan(&app, json!({ "qr_payload": QR })).await;
    let (status, error) = connect(&app, &body["device"]["id"]).await;
    assert_eq!(
        (status, error["error"].as_str().unwrap()),
        (StatusCode::SERVICE_UNAVAILABLE, "bluetooth_unavailable")
    );
    let (status, error) = connect(&app, &json!(999)).await;
    assert_eq!(
        (status, error["error"].as_str().unwrap()),
        (StatusCode::NOT_FOUND, "device_not_found")
    );
    assert_eq!(sent(&commands), Vec::<Value>::new());

    let unset = home_link::app(home_link::open_db(":memory:").unwrap(), None);
    let (_, body) = scan(&unset, json!({ "qr_payload": QR })).await;
    assert_eq!(body["device"]["state"], Value::Null);
    let (status, error) = connect(&unset, &body["device"]["id"]).await;
    assert_eq!(
        (status, error["error"].as_str().unwrap()),
        (
            StatusCode::SERVICE_UNAVAILABLE,
            "matter_server_not_configured"
        )
    );
}

#[tokio::test]
async fn connecting_a_device_the_ledger_already_holds_keeps_that_row() {
    let (addr, _, _) = fake_matter(
        server_info(true, false),
        Commission::Node(tapo_node()),
        json!({}),
    )
    .await;
    let (db, sql) = ledger();
    let app = commissioning_app(addr, db);
    let old = add_device(
        &app,
        &sql,
        json!({ "vendor": "Tapo", "serial_number": TAPO, "name": "読書灯" }),
    )
    .await;
    let label = create_label(&app, json!({ "name": "夜" })).await;
    assign(&app, &old, &[&label]).await;
    ignore(&app, &[old["id"].as_i64().unwrap()]).await;

    // Reset and scanned again, the device is connected onto its old row.
    let (_, scanned) = scan(&app, json!({ "qr_payload": QR })).await;
    let (status, body) = connect(&app, &scanned["device"]["id"]).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let device = &body["device"];
    assert_eq!(
        (
            &device["id"],
            &device["name"],
            &device["ignored"],
            &device["labels"][0]["name"],
            &device["state"],
        ),
        (
            &old["id"],
            &json!("読書灯"),
            &json!(true),
            &json!("夜"),
            &json!("connected"),
        )
    );
    let (_, list) = call(&app, "GET", "/api/devices", None).await;
    assert_eq!(list.as_array().unwrap().len(), 1);
    let (_, stored) = call(&app, "GET", &format!("/api/devices/{}", old["id"]), None).await;
    assert_eq!(stored["qr_payload"], QR);
}

#[tokio::test]
async fn a_reset_device_still_served_unanswering_connects_again_and_its_old_node_goes() {
    let (addr, commands, nodes) = fake_matter(
        server_info(true, false),
        Commission::Node(tapo_node()),
        json!({}),
    )
    .await;
    // Reset by its power switch, the bulb left its old node behind, never to answer again.
    let stale = json!({ "node_id": 9, "available": false, "attributes": {
        "0/40/1": "Tapo", "0/40/15": TAPO, "0/40/3": "Smart Bulb",
    }});
    let bridge = json!({ "node_id": 3, "available": true, "attributes": {
        "0/40/1": "Aqara", "0/40/15": "hub", "2/57/1": "Tapo", "2/57/15": TAPO,
    }});
    nodes.lock().unwrap().extend([bridge, stale]);
    let (db, sql) = ledger();
    let app = commissioning_app(addr, db);
    let old = add_device(
        &app,
        &sql,
        json!({ "vendor": "Tapo", "serial_number": TAPO, "name": "キッチン1", "qr_payload": QR }),
    )
    .await;
    assert_eq!(old["state"], "no_response");

    let (status, body) = connect(&app, &old["id"]).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        (
            &body["node_id"],
            &body["device"]["id"],
            &body["device"]["state"]
        ),
        (&json!(17), &old["id"], &json!("connected"))
    );
    let removed: Vec<_> = sent(&commands)
        .into_iter()
        .filter(|c| c["command"] == "remove_node")
        .map(|c| c["args"].clone())
        .collect();
    // Only the node of the device alone goes, not a bridge that lists it.
    assert_eq!(removed, vec![json!({ "node_id": 9 })]);
    let (_, list) = call(&app, "GET", "/api/devices", None).await;
    assert_eq!(states(&list), vec![json!("connected")]);
}

/// The device on `node` alone, and a bridge on node 3 that lists the same device.
fn tapo_alone_and_bridged(node: u64) -> [Value; 2] {
    [
        json!({ "node_id": node, "available": false, "attributes": {
            "0/40/1": "Tapo", "0/40/15": TAPO, "0/40/3": "Smart Bulb",
        }}),
        json!({ "node_id": 3, "available": true, "attributes": {
            "0/40/1": "Aqara", "0/40/15": "hub", "2/57/1": "Tapo", "2/57/15": TAPO,
        }}),
    ]
}

fn removed_nodes(commands: &Arc<Mutex<Vec<Value>>>) -> Vec<Value> {
    sent(commands)
        .into_iter()
        .filter(|c| c["command"] == "remove_node")
        .map(|c| c["args"]["node_id"].clone())
        .collect()
}

#[tokio::test]
async fn deleting_a_device_removes_its_own_node_but_not_a_bridge_listing_it() {
    let (addr, commands, nodes) =
        fake_matter(server_info(true, false), Commission::Silent, json!({})).await;
    nodes.lock().unwrap().extend(tapo_alone_and_bridged(9));
    let (db, sql) = ledger();
    let app = commissioning_app(addr, db);
    let device = add_device(
        &app,
        &sql,
        json!({ "vendor": "Tapo", "serial_number": TAPO, "name": "物置き1" }),
    )
    .await;
    let uri = format!("/api/devices/{}", device["id"]);
    let (status, body) = call(&app, "DELETE", &uri, None).await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    assert_eq!(removed_nodes(&commands), vec![json!(9)]);
    let left: Vec<_> = nodes
        .lock()
        .unwrap()
        .iter()
        .map(|n| n["node_id"].clone())
        .collect();
    assert_eq!(left, vec![json!(3)]);
    let (status, _) = call(&app, "GET", &uri, None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn a_device_whose_node_cannot_be_removed_stays_in_the_ledger() {
    let closed = TcpListener::bind("127.0.0.1:0")
        .await
        .unwrap()
        .local_addr()
        .unwrap();
    let (db, sql) = ledger();
    let app = commissioning_app(closed, db);
    let device = add_device(
        &app,
        &sql,
        json!({ "vendor": "Tapo", "serial_number": TAPO }),
    )
    .await;
    let uri = format!("/api/devices/{}", device["id"]);
    let (status, error) = call(&app, "DELETE", &uri, None).await;
    assert_eq!(
        (status, error["error"].as_str().unwrap()),
        (StatusCode::BAD_GATEWAY, "matter_server_unreachable")
    );
    let (status, _) = call(&app, "GET", &uri, None).await;
    assert_eq!(status, StatusCode::OK);
}

#[tokio::test]
async fn a_node_outside_the_ledger_is_removed_from_the_lights_screen() {
    let (addr, commands, nodes) =
        fake_matter(server_info(true, false), Commission::Silent, json!({})).await;
    nodes.lock().unwrap().extend(tapo_alone_and_bridged(81));
    let (db, sql) = ledger();
    let app = commissioning_app(addr, db);

    // A ledger device's node goes with the device, from its own page.
    let device = add_device(
        &app,
        &sql,
        json!({ "vendor": "Tapo", "serial_number": TAPO }),
    )
    .await;
    let (status, error) = call(&app, "DELETE", "/api/lights/nodes/81", None).await;
    assert_eq!(
        (status, error["error"].as_str().unwrap()),
        (StatusCode::CONFLICT, "device_in_ledger")
    );
    assert!(removed_nodes(&commands).is_empty());

    sql.execute(
        "DELETE FROM devices WHERE id = ?1",
        [device["id"].as_i64().unwrap()],
    )
    .unwrap();
    let (status, body) = call(&app, "DELETE", "/api/lights/nodes/81", None).await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    assert_eq!(removed_nodes(&commands), vec![json!(81)]);
    let (status, error) = call(&app, "DELETE", "/api/lights/nodes/81", None).await;
    assert_eq!(
        (status, error["error"].as_str().unwrap()),
        (StatusCode::NOT_FOUND, "node_not_found")
    );
}

#[tokio::test]
async fn devices_are_named_by_patch() {
    let (app, _) = ledger_app();
    let (_, body) = scan(&app, json!({ "qr_payload": QR })).await;
    let uri = format!("/api/devices/{}", body["device"]["id"]);

    let (status, device) = call(&app, "PATCH", &uri, Some(json!({ "name": " 押入れ1 " }))).await;
    assert_eq!(status, StatusCode::OK, "{device}");
    assert_eq!(device["name"], "押入れ1");
    let (status, device) = call(&app, "PATCH", &uri, Some(json!({ "name": "" }))).await;
    assert_eq!(status, StatusCode::OK, "{device}");

    for (body, status, code) in [
        (
            json!({ "name": "x".repeat(101) }),
            StatusCode::BAD_REQUEST,
            "invalid_device_name",
        ),
        (
            json!({ "name": null }),
            StatusCode::BAD_REQUEST,
            "invalid_device_update",
        ),
        (
            json!({ "room_id": 1 }),
            StatusCode::BAD_REQUEST,
            "invalid_device_update",
        ),
        (json!({}), StatusCode::BAD_REQUEST, "invalid_device_update"),
        (
            json!({ "name": "y", "color": 1 }),
            StatusCode::BAD_REQUEST,
            "invalid_device_update",
        ),
    ] {
        let (got, error) = call(&app, "PATCH", &uri, Some(body.clone())).await;
        assert_eq!(
            (got, error["error"].as_str().unwrap()),
            (status, code),
            "{body}"
        );
    }
    let (_, device) = call(&app, "GET", &uri, None).await;
    assert_eq!(device["name"], "");
}

#[tokio::test]
async fn opening_a_v0_1_30_ledger_keeps_its_lights_connected_with_their_labels() {
    let scratch = Scratch::new("v6");
    let path = scratch.path().join("home-link.db");
    {
        // The schema of v0.1.30 (user_version 6).
        let old = rusqlite::Connection::open(&path).unwrap();
        old.execute_batch(&format!(
            "CREATE TABLE rooms (id INTEGER PRIMARY KEY, name TEXT NOT NULL UNIQUE);
            CREATE TABLE settings (key TEXT PRIMARY KEY, value TEXT NOT NULL);
            CREATE TABLE labels (
                id INTEGER PRIMARY KEY,
                name TEXT NOT NULL UNIQUE,
                day_level INTEGER,
                night_level INTEGER,
                cool_kelvin INTEGER,
                warm_kelvin INTEGER
            , boost TEXT, dedicated INTEGER NOT NULL DEFAULT 0);
            CREATE TABLE device_labels (
                device_id INTEGER NOT NULL REFERENCES devices(id) ON DELETE CASCADE,
                label_id INTEGER NOT NULL REFERENCES labels(id) ON DELETE CASCADE,
                PRIMARY KEY (device_id, label_id)
            );
            CREATE TABLE \"devices\" (
                id INTEGER PRIMARY KEY,
                room_id INTEGER NOT NULL REFERENCES rooms(id) ON DELETE RESTRICT,
                qr_payload TEXT UNIQUE,
                vendor TEXT,
                serial_number TEXT,
                mac TEXT UNIQUE,
                name TEXT NOT NULL DEFAULT '',
                created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%SZ', 'now')),
                ignored INTEGER NOT NULL DEFAULT 0,
                UNIQUE (vendor, serial_number),
                CHECK (qr_payload IS NOT NULL OR serial_number IS NOT NULL)
            );
            PRAGMA user_version = 6;
            INSERT INTO rooms (name) VALUES ('リビング');
            INSERT INTO labels (name, warm_kelvin) VALUES ('夜', 2700);
            INSERT INTO devices (id, room_id, qr_payload, vendor, serial_number, mac, name, ignored) VALUES
                (3, 1, '{MANUAL}', 'Aqara', 'SERIAL-A', NULL, 'キッチン1', 0),
                (4, 1, '{QR}', 'Tapo', '{TAPO}', '{TAPO}', '書斎', 1);
            INSERT INTO device_labels VALUES (3, 1);"
        ))
        .unwrap();
    }
    for _ in 0..2 {
        let db = home_link::open_db(path.to_str().unwrap()).unwrap();
        let rows: Vec<Value> = db
            .prepare(
                "SELECT json_array(devices.id, name, ignored, vendor_id, product_id)
                 FROM devices ORDER BY devices.id",
            )
            .unwrap()
            .query_map([], |r| {
                Ok(serde_json::from_str(&r.get::<_, String>(0)?).unwrap())
            })
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        assert_eq!(
            rows,
            [
                json!([3, "キッチン1", 0, null, null]),
                json!([4, "書斎", 1, 0xFFF1, 0x8000]),
            ]
        );
        assert_eq!(assignments(&db), [(3, vec![1, 2]), (4, vec![2])]);
    }

    let (addr, _, nodes) =
        fake_matter(server_info(true, false), Commission::Silent, json!({})).await;
    nodes.lock().unwrap().extend([
        json!({ "node_id": 2, "available": true, "attributes": {
            "0/40/1": "Aqara", "0/40/15": "SERIAL-A", "0/40/3": "Light Bulb T2" }}),
        tapo_node(),
    ]);
    let app = wifiless_app(addr, home_link::open_db(path.to_str().unwrap()).unwrap());
    let (_, list) = call(&app, "GET", "/api/devices", None).await;
    assert_eq!(states(&list), vec![json!("connected"); 2]);
    assert_eq!(
        (&list[0]["labels"][0]["name"], &list[1]["ignored"]),
        (&json!("夜"), &json!(true))
    );
    let (status, body) = scan(&app, json!({ "qr_payload": QRS[0] })).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
}

#[tokio::test]
async fn devices_are_ignored_and_unignored_by_patch() {
    let (app, sql) = ledger_app();
    let (_, label) = call(&app, "POST", "/api/labels", Some(json!({ "name": "夜" }))).await;
    let device = add_device(
        &app,
        &sql,
        json!({ "vendor": "Aqara", "serial_number": "54ef44100126e0a6" }),
    )
    .await;
    assert_eq!(device["ignored"], false);
    let uri = format!("/api/devices/{}", device["id"]);
    call(
        &app,
        "PATCH",
        &uri,
        Some(json!({ "label_ids": [label["id"]] })),
    )
    .await;
    let labelled = json!([{ "id": label["id"], "name": "夜" }]);

    // Ignoring keeps the label; the label alone keeps the ignoring.
    let (status, device) = call(&app, "PATCH", &uri, Some(json!({ "ignored": true }))).await;
    assert_eq!(status, StatusCode::OK, "{device}");
    assert_eq!(
        (&device["ignored"], &device["labels"]),
        (&json!(true), &labelled)
    );
    let (_, list) = call(&app, "GET", "/api/devices", None).await;
    assert_eq!(list[0]["ignored"], true);
    let (_, device) = call(&app, "PATCH", &uri, Some(json!({ "label_ids": [] }))).await;
    assert_eq!(
        (&device["ignored"], &device["labels"]),
        (&json!(true), &json!([]))
    );
    let (status, device) = call(
        &app,
        "PATCH",
        &uri,
        Some(json!({ "ignored": false, "label_ids": [label["id"]] })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{device}");
    assert_eq!(
        (&device["ignored"], &device["labels"]),
        (&json!(false), &labelled)
    );

    for bad in [
        json!({ "ignored": null }),
        json!({ "ignored": "true" }),
        json!({ "ignored": 1 }),
        json!({ "ignored": true, "muted": true }),
        json!([true]),
    ] {
        let (status, error) = call(&app, "PATCH", &uri, Some(bad.clone())).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{bad}");
        assert_eq!(error["error"], "invalid_device_update", "{bad}");
    }
    let (_, device) = call(&app, "GET", &uri, None).await;
    assert_eq!(device["ignored"], false);
    let (status, _) = call(
        &app,
        "PATCH",
        "/api/devices/999",
        Some(json!({ "ignored": true })),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

/// Ignores the ledger devices at `ids`.
async fn ignore(app: &Router, ids: &[i64]) {
    for id in ids {
        let (status, body) = call(
            app,
            "PATCH",
            &format!("/api/devices/{id}"),
            Some(json!({ "ignored": true })),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
    }
}

#[tokio::test]
async fn ignored_lights_get_no_switch_and_are_not_counted() {
    let (addr, commands, _) = fake_light_server(home_nodes(), Fake::default()).await;
    let (app, sql) = light_app(addr).await;
    // The unreachable T2 behind the bridge, the reachable Tapo (読書灯, id 1) and
    // a ledger device matterjs-server does not serve.
    let mut ids = vec![1];
    for serial in ["t2-a", "gone-for-good"] {
        let vendor = if serial == "t2-a" { "Aqara" } else { "Tapo" };
        let device = add_device(
            &app,
            &sql,
            json!({ "vendor": vendor, "serial_number": serial }),
        )
        .await;
        ids.push(device["id"].as_i64().unwrap());
    }
    ignore(&app, &ids).await;

    for (action, command) in [("on", "On"), ("off", "Off")] {
        commands.lock().unwrap().clear();
        let (status, body) = call(&app, "POST", &format!("/api/lights/{action}"), None).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(
            (
                &body["switched"],
                &body["no_response"],
                &body["failed"],
                &body["missing"]
            ),
            (&json!(1), &json!(1), &json!(0), &json!(1)),
            "{body}"
        );
        assert_eq!(
            results(&body, "result"),
            [
                (
                    json!(1),
                    json!(2),
                    json!("Aqara LED Bulb T2"),
                    json!("ignored")
                ),
                (json!(1), json!(3), json!("台所"), json!("switched")),
                (json!(5), json!(1), json!("読書灯"), json!("ignored")),
                (
                    json!(16),
                    json!(1),
                    json!("Smart Bulb"),
                    json!("no_response")
                ),
            ]
        );
        assert_eq!(
            body["missing_devices"],
            json!([{ "id": 3, "name": "消えた灯", "state": "left_fabric", "left_at": null }])
        );
        let sent: Vec<_> = commands
            .lock()
            .unwrap()
            .iter()
            .map(|c| {
                (
                    c["node_id"].clone(),
                    c["endpoint_id"].clone(),
                    c["command_name"].clone(),
                )
            })
            .collect();
        assert_eq!(sent, [(json!(1), json!(3), json!(command))]);
    }

    let (_, body) = call(&app, "GET", "/api/lights", None).await;
    assert_eq!(
        (
            &body["on"],
            &body["off"],
            &body["no_response"],
            &body["missing"]
        ),
        (&json!(0), &json!(1), &json!(1), &json!(1))
    );
    assert_eq!(body["lights"][0]["state"], "ignored");
    assert_eq!(body["lights"][2]["state"], "ignored");

    // Ignoring is undone the same way.
    let (_, _) = call(
        &app,
        "PATCH",
        "/api/devices/1",
        Some(json!({ "ignored": false })),
    )
    .await;
    let (_, body) = call(&app, "POST", "/api/lights/on", None).await;
    assert_eq!(body["switched"], 2);
}

#[tokio::test]
async fn ignored_lights_get_no_adjustment() {
    let (addr, commands, _) = fake_light_server(tuning_nodes(), Fake::default()).await;
    let (home, app, _) = auto_home(addr, None).await;
    // The Tapo, third in the ledger.
    ignore(&app, &[3]).await;

    home.adjust(NIGHT, "scheduled").await;
    let (_, body) = call(&app, "GET", "/api/lights/schedule", None).await;
    assert_eq!(body["runs"][0]["lights"][2]["decision"], "ignored");
    // The Tapo is on but neither read nor written.
    assert!(!reads(&commands).contains(&(json!(5), json!(["1/6/0"]))));
    assert!(tunings(&commands).iter().all(|(node, ..)| node != 5));

    // "All on" neither switches nor adjusts it.
    commands.lock().unwrap().clear();
    let (status, body) = call(&app, "POST", "/api/lights/on", None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(
        commands
            .lock()
            .unwrap()
            .iter()
            .all(|c| c["node_id"] != 5 && c["args"]["node_id"] != 5)
    );
    let (_, body) = call(&app, "GET", "/api/lights/schedule", None).await;
    assert_eq!(body["runs"][0]["trigger"], "lights_on");
    assert_eq!(body["runs"][0]["lights"][2]["decision"], "ignored");
}

#[test]
fn opening_a_version_4_ledger_moves_each_lights_label_to_its_labels() {
    let scratch = Scratch::new("v4");
    let path = scratch.path().join("home-link.db");
    {
        let old = home_link::open_db(path.to_str().unwrap()).unwrap();
        old.execute_batch(
            "PRAGMA foreign_keys = OFF;
            DROP TABLE label_schedules;
            DROP TABLE device_labels;
            DROP TABLE devices;
            DROP TABLE labels;
            CREATE TABLE labels (
                id INTEGER PRIMARY KEY,
                name TEXT NOT NULL UNIQUE,
                day_level INTEGER,
                night_level INTEGER,
                cool_kelvin INTEGER,
                warm_kelvin INTEGER
            );
            CREATE TABLE rooms (id INTEGER PRIMARY KEY, name TEXT NOT NULL UNIQUE);
            CREATE TABLE devices (
                id INTEGER PRIMARY KEY,
                room_id INTEGER NOT NULL REFERENCES rooms(id) ON DELETE RESTRICT,
                qr_payload TEXT UNIQUE,
                vendor TEXT,
                serial_number TEXT,
                mac TEXT UNIQUE,
                name TEXT NOT NULL DEFAULT '',
                created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%SZ', 'now')),
                label_id INTEGER REFERENCES labels(id) ON DELETE SET NULL,
                ignored INTEGER NOT NULL DEFAULT 0,
                UNIQUE (vendor, serial_number),
                CHECK (qr_payload IS NOT NULL OR serial_number IS NOT NULL)
            );
            PRAGMA user_version = 4;
            INSERT INTO rooms (name) VALUES ('リビング');
            INSERT INTO labels (name, night_level, warm_kelvin) VALUES ('キッチン', 76, 2700);
            INSERT INTO labels (name, warm_kelvin) VALUES ('ゲームPC', 3500);
            INSERT INTO devices (id, room_id, vendor, serial_number, mac, name, label_id, ignored) VALUES
                (3, 1, 'Aqara', 'a', NULL, 'キッチン1', 1, 0), (4, 1, 'Tapo', 'b', 'AABBCCDDEEFF', 'ゲームPC1', 2, 0),
                (5, 1, 'Aqara', 'c', NULL, '消えた灯', NULL, 1);",
        )
        .unwrap();
    }
    for _ in 0..2 {
        let db = home_link::open_db(path.to_str().unwrap()).unwrap();
        assert_eq!(
            assignments(&db),
            [(3, vec![1, 3]), (4, vec![2, 3]), (5, vec![3])]
        );
        let kept: Vec<(String, Option<String>, bool)> = db
            .prepare("SELECT name, mac, ignored FROM devices ORDER BY id")
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        assert_eq!(
            kept,
            [
                ("キッチン1".into(), None, false),
                ("ゲームPC1".into(), Some("AABBCCDDEEFF".into()), false),
                ("消えた灯".into(), None, true),
            ]
        );
        let has_label_id: bool = db
            .query_row(
                "SELECT EXISTS (SELECT 1 FROM pragma_table_info('devices') WHERE name = 'label_id')",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert!(!has_label_id);
        // Deleting a device or a label drops its assignments.
        let fk: Vec<(String,)> = db
            .prepare(
                "SELECT \"table\" FROM pragma_foreign_key_list('device_labels') ORDER BY \"table\"",
            )
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?,)))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        assert_eq!(fk, [("devices".into(),), ("labels".into(),)]);
    }
    let db = home_link::open_db(path.to_str().unwrap()).unwrap();
    db.execute("DELETE FROM devices WHERE id = 3", []).unwrap();
    db.execute("DELETE FROM labels WHERE id IN (2, 3)", [])
        .unwrap();
    let left: i64 = db
        .query_row("SELECT count(*) FROM device_labels", [], |r| r.get(0))
        .unwrap();
    assert_eq!(left, 0);
}

async fn create_label(app: &Router, body: Value) -> Value {
    let (status, label) = call(app, "POST", "/api/labels", Some(body)).await;
    assert_eq!(status, StatusCode::CREATED, "{label}");
    label
}

async fn assign(app: &Router, device: &Value, labels: &[&Value]) -> (StatusCode, Value) {
    let ids: Vec<_> = labels.iter().map(|l| l["id"].clone()).collect();
    call(
        app,
        "PATCH",
        &format!("/api/devices/{}", device["id"]),
        Some(json!({ "label_ids": ids })),
    )
    .await
}

#[tokio::test]
async fn a_light_takes_several_labels_of_any_traits() {
    let (app, sql) = ledger_app();
    let t2 = add_device(
        &app,
        &sql,
        json!({ "vendor": "Aqara", "serial_number": "t2-b", "name": "キッチン1" }),
    )
    .await;
    let ambient_label = create_label(&app, json!({ "name": "ambient", "auto": true })).await;
    let living = create_label(&app, json!({ "name": "living", "auto": true })).await;
    let kitchen = create_label(
        &app,
        json!({ "name": "kitchen", "override_level": 203, "override_kelvin": 5000 }),
    )
    .await;

    // The order given does not matter, nor a label given twice.
    let (status, device) = assign(&app, &t2, &[&kitchen, &ambient_label, &living, &kitchen]).await;
    assert_eq!(status, StatusCode::OK, "{device}");
    assert_eq!(
        device["labels"],
        json!([
            { "id": ambient_label["id"], "name": "ambient" },
            { "id": living["id"], "name": "living" },
            { "id": kitchen["id"], "name": "kitchen" },
        ])
    );
    let (_, labels) = call(&app, "GET", "/api/labels", None).await;
    let counts: Vec<_> = labels
        .as_array()
        .unwrap()
        .iter()
        .map(|l| l["device_count"].clone())
        .collect();
    assert_eq!(counts, [json!(1), json!(1), json!(1)]);

    // Deleting one label keeps the others.
    let (status, _) = call(
        &app,
        "DELETE",
        &format!("/api/labels/{}", living["id"]),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (_, device) = call(&app, "GET", &format!("/api/devices/{}", t2["id"]), None).await;
    assert_eq!(device["labels"].as_array().unwrap().len(), 2);
}

/// `(node_id, endpoint, command_name)` of every On/Off command.
fn switches(commands: &Arc<Mutex<Vec<Value>>>) -> Vec<(Value, Value, Value)> {
    commands
        .lock()
        .unwrap()
        .iter()
        .filter(|c| c["cluster_id"] == 6)
        .map(|c| {
            (
                c["node_id"].clone(),
                c["endpoint_id"].clone(),
                c["command_name"].clone(),
            )
        })
        .collect()
}

async fn boost(app: &Router, label: &str) -> (StatusCode, Value) {
    call(
        app,
        "POST",
        "/api/lights/boost",
        Some(json!({ "label": label })),
    )
    .await
}

fn at_once(command: &str, cluster: u64, value: u64) -> (Value, Value, Value) {
    let payload = if cluster == 8 {
        json!({ "level": value, "transitionTime": 0, "optionsMask": 1, "optionsOverride": 1 })
    } else {
        json!({ "colorTemperatureMireds": value, "transitionTime": 0, "optionsMask": 1, "optionsOverride": 1 })
    };
    (json!(cluster), json!(command), payload)
}

/// A release's tuning of a light left on: at once, but without `ExecuteIfOff`.
fn released(level: u64, mireds: u64) -> [(Value, Value, Value); 2] {
    [
        (
            json!(8),
            json!("MoveToLevel"),
            json!({ "level": level, "transitionTime": 0, "optionsMask": 0, "optionsOverride": 0 }),
        ),
        (
            json!(768),
            json!("MoveToColorTemperature"),
            json!({ "colorTemperatureMireds": mireds, "transitionTime": 0, "optionsMask": 0, "optionsOverride": 0 }),
        ),
    ]
}

/// The commands but On/Off sent to `(node, endpoint)`.
fn tunings_of(
    commands: &Arc<Mutex<Vec<Value>>>,
    node: u64,
    endpoint: u64,
) -> Vec<(Value, Value, Value)> {
    tunings(commands)
        .into_iter()
        .filter(|(n, e, ..)| (n, e) == (&json!(node), &json!(endpoint)))
        .map(|(_, _, cluster, command, payload)| (cluster, command, payload))
        .collect()
}

fn boosted(labels: &Value) -> Vec<(Value, Value)> {
    labels
        .as_array()
        .unwrap()
        .iter()
        .map(|l| (l["name"].clone(), l["boosted"].clone()))
        .collect()
}

const SESAME_UUID: &str = "3DE4DE72-AAF9-25C1-8D0F-C9E019BB060C";
const SESAME_API_KEY: &str = "test-api-key-6f1d2c";
const SESAME_SECRET: &str = "2b7e151628aed2a6abf7158809cf4f3c";
const PEER: [u8; 4] = [192, 168, 1, 50];

/// One unlock as the fake CANDY HOUSE received it: path, `x-api-key` and JSON body.
type Received = Arc<Mutex<Vec<(String, String, Value)>>>;

/// A CANDY HOUSE stand-in answering every command with `status`.
async fn fake_candy_house(status: StatusCode) -> (String, Received) {
    let received = Received::default();
    let log = received.clone();
    let app = Router::new().route(
        "/api/sesame2/{uuid}/cmd",
        axum::routing::post(
            move |uri: axum::http::Uri, headers: axum::http::HeaderMap, body: String| async move {
                let key = headers["x-api-key"].to_str().unwrap().to_owned();
                let body = serde_json::from_str(&body).unwrap();
                log.lock().unwrap().push((uri.path().to_owned(), key, body));
                status
            },
        ),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (format!("http://{addr}"), received)
}

fn door_app(sesame: Result<home_link::sesame::Config, &'static str>) -> Router {
    home_link::Home::new(home_link::open_db(":memory:").unwrap(), None)
        .with_clock(|| 1_791_856_659)
        .with_sesame(sesame)
        .router()
}

fn sesame_config(api_url: &str) -> Result<home_link::sesame::Config, &'static str> {
    home_link::sesame::Config::new(
        Some(SESAME_API_KEY),
        Some(SESAME_UUID),
        Some(SESAME_SECRET),
        api_url,
    )
}

/// The door commands: the API path's last segment and the CANDY HOUSE command code.
const DOOR: [(&str, u64); 2] = [("unlock", 83), ("lock", 82)];

/// Sends `POST /api/door/{action}` as if from `ip`.
async fn door_from(
    app: &Router,
    action: &str,
    ip: impl Into<std::net::IpAddr>,
) -> (StatusCode, String) {
    let mut request = Request::builder()
        .method("POST")
        .uri(format!("/api/door/{action}"))
        .body(Body::empty())
        .unwrap();
    request
        .extensions_mut()
        .insert(axum::extract::ConnectInfo(SocketAddr::new(
            ip.into(),
            50_000,
        )));
    let response = app.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    (status, String::from_utf8(bytes.to_vec()).unwrap())
}

/// Lets a test's scoped subscriber see callsites other tests' threads hit first.
fn log_everywhere() {
    // While one scoped dispatcher is alive, tracing-core asks only the registering
    // thread's, so a callsite first hit on another test's thread would never log;
    // a second one kept alive makes it ask every live dispatcher.
    static SECOND: std::sync::OnceLock<tracing::Dispatch> = std::sync::OnceLock::new();
    SECOND.get_or_init(|| tracing::Dispatch::new(tracing::subscriber::NoSubscriber::default()));
}

/// Collects every log line, at every level, written while the guard lives.
fn capture_logs() -> (Arc<Mutex<Vec<u8>>>, tracing::subscriber::DefaultGuard) {
    #[derive(Clone)]
    struct Logs(Arc<Mutex<Vec<u8>>>);
    impl std::io::Write for Logs {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    log_everywhere();
    let logs = Arc::new(Mutex::new(Vec::new()));
    let writer = Logs(logs.clone());
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::TRACE)
        .with_ansi(false)
        .with_writer(move || writer.clone())
        .finish();
    (logs, tracing::subscriber::set_default(subscriber))
}

fn assert_no_keys(text: &str) {
    assert!(!text.contains(SESAME_API_KEY), "API key leaked: {text}");
    assert!(
        !text.to_lowercase().contains(&SESAME_UUID.to_lowercase()),
        "UUID leaked: {text}"
    );
    assert!(
        !text.to_lowercase().contains(SESAME_SECRET),
        "secret key leaked: {text}"
    );
}

#[tokio::test]
async fn door_commands_are_signed_and_sent_to_candy_house() {
    let (logs, _guard) = capture_logs();
    for (action, cmd) in DOOR {
        let (api_url, received) = fake_candy_house(StatusCode::OK).await;
        let app = door_app(sesame_config(&api_url));

        let (status, body) = door_from(&app, action, PEER).await;
        assert_eq!(status, StatusCode::OK, "{action}: {body}");
        assert_eq!(
            serde_json::from_str::<Value>(&body).unwrap(),
            json!({ "status": "accepted" })
        );
        assert_no_keys(&body);
        let (status, _) =
            door_from(&app, action, "fd00::5".parse::<std::net::IpAddr>().unwrap()).await;
        assert_eq!(status, StatusCode::OK, "{action}");

        let received = received.lock().unwrap().clone();
        assert_eq!(received.len(), 2, "{action}");
        let (path, key, command) = &received[0];
        assert_eq!(path, &format!("/api/sesame2/{SESAME_UUID}/cmd"));
        assert_eq!(key, SESAME_API_KEY);
        // The signature for 1791856659 (bytes 90 cd 6a), computed with `openssl mac ... CMAC`.
        assert_eq!(
            command,
            &json!({ "cmd": cmd, "history": "aG9tZS1saW5r", "sign": "48751c14a4d146ec34bfd1d580c74164" }),
            "{action}"
        );
    }
    let logs = String::from_utf8(logs.lock().unwrap().clone()).unwrap();
    for accepted in ["unlock accepted", "lock accepted"] {
        assert!(logs.contains(accepted), "logs were not captured: {logs}");
    }
    assert_no_keys(&logs);
}

#[tokio::test]
async fn door_commands_go_out_as_chrome_and_give_up_on_a_silent_candy_house() {
    let (logs, _guard) = capture_logs();
    // Answers with the agent it was sent, refusing with a body that must stay out of the logs.
    let agents = Arc::new(Mutex::new(Vec::new()));
    let seen = agents.clone();
    let app = Router::new().route(
        "/api/sesame2/{uuid}/cmd",
        axum::routing::post(move |headers: axum::http::HeaderMap| async move {
            let agent = headers
                .get("user-agent")
                .map(|a| a.to_str().unwrap().to_owned());
            seen.lock().unwrap().push(agent);
            (StatusCode::FORBIDDEN, "refused-body-6d3a")
        }),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let refusing = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let (status, _) = door_from(
        &door_app(sesame_config(&format!("http://{refusing}"))),
        "unlock",
        PEER,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_GATEWAY);
    assert_eq!(
        *agents.lock().unwrap(),
        [Some(home_link::outside::USER_AGENT.to_owned())]
    );
    assert!(home_link::outside::USER_AGENT.contains("Chrome/"));

    // Accepts the connection and never answers.
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let silent = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let mut held = Vec::new();
        loop {
            held.push(listener.accept().await.unwrap());
        }
    });
    let app = door_app(sesame_config(&format!("http://{silent}")));
    let (status, body) = within(
        "a door command to a silent CANDY HOUSE",
        Duration::from_secs(12),
        door_from(&app, "lock", PEER),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_GATEWAY, "{body}");
    assert_eq!(
        serde_json::from_str::<Value>(&body).unwrap()["error"],
        "sesame_unreachable"
    );
    let logs = String::from_utf8(logs.lock().unwrap().clone()).unwrap();
    assert!(!logs.contains("refused-body-6d3a"), "{logs}");
}

#[tokio::test]
async fn door_commands_report_refusals_and_lost_connections_as_failures() {
    let (logs, _guard) = capture_logs();
    let (refusing, _) = fake_candy_house(StatusCode::UNAUTHORIZED).await;

    // Accepts the connection, then drops it without answering.
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let dropping = listener.local_addr().unwrap();
    tokio::spawn(async move {
        loop {
            let (socket, _) = listener.accept().await.unwrap();
            drop(socket);
        }
    });
    // Nothing listens there any more.
    let closed = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let closed_addr = closed.local_addr().unwrap();
    drop(closed);

    for (action, _) in DOOR {
        let (status, body) = door_from(&door_app(sesame_config(&refusing)), action, PEER).await;
        assert_eq!(status, StatusCode::BAD_GATEWAY, "{action}: {body}");
        let error: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(error["error"], "sesame_rejected");
        assert!(error["message"].as_str().unwrap().contains("401"), "{body}");
        assert_no_keys(&body);

        for addr in [dropping, closed_addr] {
            let app = door_app(sesame_config(&format!("http://{addr}")));
            let (status, body) = door_from(&app, action, PEER).await;
            assert_eq!(status, StatusCode::BAD_GATEWAY, "{action}: {body}");
            assert_eq!(
                serde_json::from_str::<Value>(&body).unwrap()["error"],
                "sesame_unreachable"
            );
            assert_no_keys(&body);
        }
    }

    let logs = String::from_utf8(logs.lock().unwrap().clone()).unwrap();
    assert!(
        logs.contains("CANDY HOUSE unreachable"),
        "logs were not captured: {logs}"
    );
    assert_no_keys(&logs);
}

#[tokio::test]
async fn door_commands_without_settings_say_so_and_leave_other_apis_working() {
    let app = door_app(home_link::sesame::Config::new(
        None,
        None,
        None,
        "http://unused",
    ));
    for (action, _) in DOOR {
        let (status, body) = door_from(&app, action, PEER).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{action}: {body}");
        let error: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(error["error"], "sesame_not_configured");
        assert!(
            error["message"]
                .as_str()
                .unwrap()
                .contains("SESAME_API_KEY"),
            "{body}"
        );
        // The plain app, as built from the environment, has no SESAME either.
        let (status, _) = door_from(&app_unset(), action, PEER).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{action}");
    }

    let (status, _) = call(&app, "GET", "/api/labels", None).await;
    assert_eq!(status, StatusCode::OK);
}

fn app_unset() -> Router {
    home_link::app(home_link::open_db(":memory:").unwrap(), None)
}

#[tokio::test]
async fn door_commands_reach_candy_house_from_any_address() {
    for (action, cmd) in DOOR {
        let (api_url, received) = fake_candy_house(StatusCode::OK).await;
        let app = door_app(sesame_config(&api_url));
        let ips = [
            "192.168.1.50",
            "127.0.0.1",
            "172.17.0.1",
            "100.128.0.1",
            "::1",
            "::ffff:192.168.1.50",
        ];
        for ip in ips {
            let (status, body) =
                door_from(&app, action, ip.parse::<std::net::IpAddr>().unwrap()).await;
            assert_eq!(status, StatusCode::OK, "{action} {ip}: {body}");
        }
        let received = received.lock().unwrap().clone();
        assert_eq!(received.len(), ips.len(), "{action}");
        assert!(received.iter().all(|(_, _, command)| command["cmd"] == cmd));
    }
}

/// How the fake bulb takes a move to another Wi-Fi.
#[derive(Clone, Copy, PartialEq)]
enum Join {
    /// Answers `ConnectNetwork` and completes on the new network.
    Answers,
    /// Leaves without answering `ConnectNetwork`; the first completion fails, the next lands,
    /// and matterjs-server cannot read it again yet.
    Silent,
    /// Refuses the new network in its `ConnectNetwork` answer, then answers on the old one.
    Refuses,
    /// Never comes up on the new network; after the fail-safe it answers on the old one.
    Reverts,
    /// Never answers again.
    Lost,
}

const HOME_2G: &str = "aG9tZS0yZw==";
const IOT_2G: &str = "aW90LTJn";
const IOT_PASSWORD_BASE64: &str = "aW90LWhpbWl0c3UtOTFjMg==";

/// A Tapo bulb on Wi-Fi "home-2g", the only network it holds.
fn wifi_bulb() -> Value {
    json!({ "node_id": 17, "available": true, "attributes": {
        "0/40/1": "Tapo", "0/40/15": TAPO, "0/40/3": "Smart Bulb",
        "0/49/65532": 1, "0/49/0": 1, "0/49/1": [{ "0": HOME_2G, "1": true }],
    }})
}

/// Serves `nodes` and answers a Wi-Fi move the way `join` says, recording every command.
/// Like matterjs-server, the nodes served keep the old network until the bulb is interviewed.
async fn fake_mover(mut nodes: Value, join: Join) -> (SocketAddr, Arc<Mutex<Vec<Value>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let commands = Arc::new(Mutex::new(Vec::new()));
    let seen = commands.clone();
    tokio::spawn(async move {
        let completions = AtomicUsize::new(0);
        loop {
            let (stream, _) = listener.accept().await.unwrap();
            let mut ws = tokio_tungstenite::accept_async(stream).await.unwrap();
            ws.send(Message::text(server_info(true, false).to_string()))
                .await
                .unwrap();
            while let Some(Ok(Message::Text(text))) = ws.next().await {
                let command: Value = serde_json::from_str(&text).unwrap();
                seen.lock().unwrap().push(command.clone());
                let id = command["message_id"].clone();
                let ok = |result: Value| json!({ "message_id": id, "result": result });
                let unreachable = json!({ "message_id": id, "error_code": 0, "details": "Node 17 is not connected" });
                let networking =
                    |status: u64| ok(json!({ "networkingStatus": status, "networkIndex": 0 }));
                let reply = match command["command"].as_str().unwrap() {
                    "get_nodes" => ok(nodes.clone()),
                    "remove_wifi_credentials" => ok(json!({})),
                    "interview_node" if join == Join::Silent => unreachable,
                    "interview_node" => {
                        nodes[0]["attributes"]["0/49/1"] = json!([{ "0": IOT_2G, "1": true }]);
                        ok(Value::Null)
                    }
                    "read_attribute" if join == Join::Lost => unreachable,
                    "read_attribute" => ok(json!({ "0/49/1": [{ "0": HOME_2G, "1": true }] })),
                    "device_command" => match command["args"]["command_name"].as_str().unwrap() {
                        "ArmFailSafe" => ok(json!({ "errorCode": 0, "debugText": "" })),
                        "RemoveNetwork" | "AddOrUpdateWiFiNetwork" => networking(0),
                        "ConnectNetwork" => match join {
                            Join::Answers => networking(0),
                            // AuthFailure.
                            Join::Refuses => networking(7),
                            _ => continue,
                        },
                        "CommissioningComplete" => {
                            let attempt = completions.fetch_add(1, Ordering::Relaxed);
                            match join {
                                Join::Answers => ok(json!({ "errorCode": 0, "debugText": "" })),
                                Join::Silent if attempt > 0 => {
                                    ok(json!({ "errorCode": 0, "debugText": "" }))
                                }
                                _ => unreachable,
                            }
                        }
                        other => panic!("unexpected device command {other}"),
                    },
                    other => panic!("unexpected command {other}"),
                };
                ws.send(Message::text(reply.to_string())).await.unwrap();
            }
        }
    });
    (addr, commands)
}

/// A ledger with the bulb and "home-2g" and "iot-2g" saved, "iot-2g" for devices.
async fn moving_app(addr: SocketAddr) -> (Router, rusqlite::Connection, Value) {
    let (db, sql) = ledger();
    sql.execute(
        "INSERT INTO wifi_networks (ssid, password, for_devices) VALUES ('home-2g', ?1, 0), ('iot-2g', ?2, 1)",
        [PASSWORD, IOT_PASSWORD],
    )
    .unwrap();
    let app = home_link::Home::new(db, Some(format!("ws://{addr}/ws")))
        .with_wifi_move_times(home_link::commission::MoveTimes {
            fail_safe: std::time::Duration::from_secs(1),
            connect: std::time::Duration::from_millis(200),
            retry: std::time::Duration::from_millis(50),
            settle: std::time::Duration::from_millis(300),
        })
        .router();
    let device = add_device(
        &app,
        &sql,
        json!({ "qr_payload": QR, "vendor": "Tapo", "serial_number": TAPO, "mac": TAPO, "name": "押入れ1" }),
    )
    .await;
    (app, sql, device)
}

async fn move_wifi(app: &Router, device: &Value) -> (StatusCode, Value) {
    call(
        app,
        "POST",
        &format!("/api/devices/{}/wifi", device["id"]),
        None,
    )
    .await
}

/// The device commands sent, by name, with the other commands but reading nodes.
fn moves(commands: &Arc<Mutex<Vec<Value>>>) -> Vec<Value> {
    sent(commands)
        .iter()
        .map(|c| match c["command"].as_str().unwrap() {
            "device_command" => c["args"]["command_name"].clone(),
            other => json!(other),
        })
        .collect()
}

/// No table but the saved networks holds `secret`.
fn assert_only_saved(sql: &rusqlite::Connection, secret: &str) {
    let tables: Vec<String> = sql
        .prepare("SELECT name FROM sqlite_master WHERE type = 'table' AND name != 'wifi_networks'")
        .unwrap()
        .query_map([], |row| row.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    for table in tables {
        let rows: Vec<String> = sql
            .prepare(&format!(
                "SELECT quote(t.*) FROM (SELECT * FROM \"{table}\") AS t"
            ))
            .and_then(|mut s| {
                s.query_map([], |row| row.get::<_, String>(0))?
                    .collect::<Result<Vec<_>, _>>()
            })
            .unwrap_or_default();
        assert!(
            rows.iter().all(|row| !row.contains(secret)),
            "{table} holds the password"
        );
    }
}

#[tokio::test]
async fn devices_show_the_wifi_they_are_on() {
    let (addr, _) = fake_mover(json!([wifi_bulb()]), Join::Answers).await;
    let (app, _, device) = moving_app(addr).await;
    assert_eq!(device["wifi_ssid"], "home-2g");
    let (_, list) = call(&app, "GET", "/api/devices", None).await;
    assert_eq!(list[0]["wifi_ssid"], "home-2g");
}

#[tokio::test]
async fn a_bulb_moves_to_the_wifi_for_devices_under_a_fail_safe() {
    let (logs, _guard) = capture_logs();
    let (addr, commands) = fake_mover(json!([wifi_bulb()]), Join::Answers).await;
    let (app, sql, device) = moving_app(addr).await;
    let (status, body) = move_wifi(&app, &device).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["device"]["wifi_ssid"], "iot-2g");
    assert_eq!(
        moves(&commands),
        [
            "ArmFailSafe",
            "RemoveNetwork",
            "AddOrUpdateWiFiNetwork",
            "ConnectNetwork",
            "CommissioningComplete",
            "interview_node",
            "remove_wifi_credentials"
        ]
    );
    assert_eq!(sent(&commands)[5]["args"], json!({ "node_id": 17 }));
    let args: Vec<Value> = sent(&commands).iter().map(|c| c["args"].clone()).collect();
    for (args, cluster) in args.iter().zip([48, 49, 49, 49, 48]) {
        assert_eq!(
            (&args["node_id"], &args["endpoint_id"], &args["cluster_id"]),
            (&json!(17), &json!(0), &json!(cluster))
        );
    }
    assert_eq!(
        args[0]["payload"],
        json!({ "expiryLengthSeconds": 1, "breadcrumb": 0 })
    );
    assert_eq!(
        args[1]["payload"],
        json!({ "networkId": HOME_2G, "breadcrumb": 0 })
    );
    assert_eq!(
        args[2]["payload"],
        json!({ "ssid": IOT_2G, "credentials": IOT_PASSWORD_BASE64, "breadcrumb": 0 })
    );
    assert_eq!(
        args[3]["payload"],
        json!({ "networkId": IOT_2G, "breadcrumb": 0 })
    );
    assert_eq!(args[4]["payload"], json!({}));

    let (_, list) = call(&app, "GET", "/api/devices", None).await;
    assert_eq!(list[0]["wifi_ssid"], "iot-2g");
    let logs = String::from_utf8(logs.lock().unwrap().clone()).unwrap();
    assert!(logs.contains("wifi"), "logs were not captured: {logs}");
    for secret in [IOT_PASSWORD, IOT_PASSWORD_BASE64] {
        assert!(!body.to_string().contains(secret) && !list.to_string().contains(secret));
        assert!(!logs.contains(secret), "password in logs: {logs}");
        assert_only_saved(&sql, secret);
    }
}

#[tokio::test]
async fn a_bulb_that_drops_off_without_answering_still_moves() {
    let (addr, commands) = fake_mover(json!([wifi_bulb()]), Join::Silent).await;
    let (app, _, device) = moving_app(addr).await;
    let (status, body) = move_wifi(&app, &device).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["device"]["wifi_ssid"], "iot-2g");
    assert_eq!(
        moves(&commands),
        [
            "ArmFailSafe",
            "RemoveNetwork",
            "AddOrUpdateWiFiNetwork",
            "ConnectNetwork",
            "CommissioningComplete",
            "CommissioningComplete",
            // Failing to read the bulb again leaves the move done.
            "interview_node",
            "remove_wifi_credentials"
        ]
    );
}

#[tokio::test]
async fn a_bulb_that_cannot_join_goes_back_to_its_wifi_and_says_so() {
    for join in [Join::Refuses, Join::Reverts] {
        let (addr, commands) = fake_mover(json!([wifi_bulb()]), join).await;
        let (app, _, device) = moving_app(addr).await;
        let started = std::time::Instant::now();
        let (status, body) = move_wifi(&app, &device).await;
        assert_eq!(
            (status, body["error"].as_str()),
            (StatusCode::UNPROCESSABLE_ENTITY, Some("wifi_reverted")),
            "{body}"
        );
        assert!(
            body["message"].as_str().unwrap().contains("iot-2g"),
            "{body}"
        );
        let moves = moves(&commands);
        assert_eq!(
            moves[..4],
            [
                "ArmFailSafe",
                "RemoveNetwork",
                "AddOrUpdateWiFiNetwork",
                "ConnectNetwork"
            ]
        );
        // The fail-safe is dropped at once, which reverts the network, and the bulb read back.
        let tail = &moves[moves.len() - 3..];
        assert_eq!(
            tail,
            ["ArmFailSafe", "read_attribute", "remove_wifi_credentials"]
        );
        let disarm = sent(&commands).into_iter().rev().nth(2).unwrap();
        assert_eq!(
            disarm["args"]["payload"],
            json!({ "expiryLengthSeconds": 0, "breadcrumb": 0 })
        );
        if join == Join::Refuses {
            assert!(!moves.contains(&json!("CommissioningComplete")));
            assert!(started.elapsed() < std::time::Duration::from_secs(1));
        }
    }
}

#[tokio::test]
async fn a_bulb_that_answers_nothing_is_said_to_be_going_back() {
    let (addr, commands) = fake_mover(json!([wifi_bulb()]), Join::Lost).await;
    let (app, _, device) = moving_app(addr).await;
    let (status, body) = move_wifi(&app, &device).await;
    assert_eq!(
        (status, body["error"].as_str()),
        (StatusCode::GATEWAY_TIMEOUT, Some("wifi_reverting")),
        "{body}"
    );
    assert_eq!(moves(&commands).last().unwrap(), "remove_wifi_credentials");
}

#[tokio::test]
async fn moving_needs_a_wifi_bulb_off_the_wifi_for_devices() {
    // Already on the Wi-Fi for devices: nothing to send.
    let mut on_iot = wifi_bulb();
    on_iot["attributes"]["0/49/1"] = json!([{ "0": IOT_2G, "1": true }]);
    let (addr, commands) = fake_mover(json!([on_iot]), Join::Lost).await;
    let (app, sql, device) = moving_app(addr).await;
    let (status, body) = move_wifi(&app, &device).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["device"]["wifi_ssid"], "iot-2g");
    assert_eq!(moves(&commands), Vec::<Value>::new());

    // Not on Wi-Fi: a Thread bulb, or one matterjs-server does not serve.
    let mut on_thread = wifi_bulb();
    on_thread["attributes"]["0/49/65532"] = json!(2);
    on_thread["attributes"]["0/49/1"] = json!([{ "0": "AAECAwQFBgc=", "1": true }]);
    for nodes in [json!([on_thread]), json!([])] {
        let (addr, commands) = fake_mover(nodes, Join::Lost).await;
        let (app, _, device) = moving_app(addr).await;
        let (status, body) = move_wifi(&app, &device).await;
        assert_eq!(
            (status, body["error"].as_str()),
            (StatusCode::CONFLICT, Some("not_on_wifi")),
            "{body}"
        );
        assert_eq!(moves(&commands), Vec::<Value>::new());
    }

    // No Wi-Fi for devices, and no such device.
    sql.execute("UPDATE wifi_networks SET for_devices = 0", [])
        .unwrap();
    let (status, body) = move_wifi(&app, &device).await;
    assert_eq!(
        (status, body["error"].as_str()),
        (StatusCode::CONFLICT, Some("wifi_not_set"))
    );
    let (status, body) = move_wifi(&app, &json!({ "id": 999 })).await;
    assert_eq!(
        (status, body["error"].as_str()),
        (StatusCode::NOT_FOUND, Some("device_not_found"))
    );
}

/// A Wi-Fi bulb, an On/Off and a Dimmable Plug-in Unit, a silent and an
/// unavailable plug, a plug behind a bridge and a sensor.
fn plug_nodes() -> Value {
    json!([
        { "node_id": 5, "available": true, "attributes": {
            "0/40/1": "Tapo", "0/40/15": TAPO, "0/40/3": "Smart Multicolor Bulb",
            "0/29/0": [{ "0": 22, "1": 1 }],
            "1/29/0": [{ "0": 269, "1": 1 }], "1/6/0": true, "1/8/0": 100,
            "1/768/65532": 16,
        }},
        { "node_id": 20, "available": true, "attributes": {
            "0/40/1": "Plugco", "0/40/15": "plug-a", "0/40/3": "Mini Plug",
            "0/29/0": [{ "0": 22, "1": 1 }],
            "1/29/0": [{ "0": 266, "1": 1 }], "1/6/0": false,
        }},
        { "node_id": 21, "available": true, "attributes": {
            "0/40/1": "Plugco", "0/40/15": "plug-b", "0/40/3": "Dimmer Plug",
            "1/29/0": [{ "0": 267, "1": 1 }], "1/6/0": true, "1/8/0": 100,
        }},
        { "node_id": 22, "available": true, "attributes": {
            "0/40/1": "Plugco", "0/40/15": "plug-c",
            "1/29/0": [{ "0": 266, "1": 1 }], "1/6/0": true,
        }},
        { "node_id": 23, "available": false, "attributes": {
            "0/40/1": "Plugco", "0/40/15": "plug-d",
            "1/29/0": [{ "0": 266, "1": 1 }], "1/6/0": true,
        }},
        { "node_id": 30, "available": true, "attributes": {
            "0/40/1": "Hubco", "0/40/15": "hub", "1/29/0": [{ "0": 14, "1": 1 }],
            "2/29/0": [{ "0": 19, "1": 2 }, { "0": 266, "1": 1 }], "2/6/0": false,
            "2/57/1": "Hubco", "2/57/15": "plug-e", "2/57/3": "Bridged Plug", "2/57/17": true,
            "3/29/0": [{ "0": 19, "1": 2 }, { "0": 770, "1": 1 }],
            "3/57/1": "Hubco", "3/57/15": "sensor", "3/57/17": true,
        }},
    ])
}

#[tokio::test]
#[allow(clippy::too_many_lines, reason = "one scenario, step after step")]
async fn plugs_get_their_kind_and_are_switched_one_at_a_time() {
    let fake = Fake {
        silent: vec![(22, 1)],
        ..Fake::default()
    };
    let (addr, commands, _) = fake_light_server(plug_nodes(), fake).await;
    let (db, sql) = ledger();
    let home =
        home_link::Home::new(db, Some(format!("ws://{addr}/ws"))).with_config(lights_config());
    let app = home.router();
    let mut ids = Vec::new();
    for (vendor, serial) in [
        ("Tapo", TAPO),
        ("Plugco", "plug-a"),
        ("Plugco", "plug-b"),
        ("Plugco", "plug-c"),
        ("Plugco", "plug-d"),
        ("Hubco", "plug-e"),
        ("Hubco", "sensor"),
        ("Hubco", "hub"),
    ] {
        let device = add_device(
            &app,
            &sql,
            json!({ "vendor": vendor, "serial_number": serial }),
        )
        .await;
        ids.push(device["id"].clone());
    }
    let unconnected = add_device(&app, &sql, json!({ "manual_code": MANUAL })).await;

    let (status, list) = call(&app, "GET", "/api/devices", None).await;
    assert_eq!(status, StatusCode::OK, "{list}");
    let kinds: Vec<_> = list
        .as_array()
        .unwrap()
        .iter()
        .map(|d| (d["kind"].clone(), d["on"].clone()))
        .collect();
    assert_eq!(
        kinds,
        [
            (json!("light"), Value::Null),
            (json!("plug"), json!(false)),
            (json!("plug"), json!(true)),
            (json!("plug"), json!(true)),
            (json!("plug"), json!(true)),
            (json!("plug"), json!(false)),
            (json!("sensor"), json!(true)),
            (json!("other"), Value::Null),
            (Value::Null, Value::Null),
        ]
    );
    assert_eq!(unconnected["kind"], Value::Null);

    let switch = |id: &Value, action: &str| format!("/api/devices/{id}/{action}");
    // Each plug's own On/Off, behind a bridge on its endpoint.
    for (id, action, node, endpoint, command, state) in [
        (&ids[1], "on", 20, 1, "On", "on"),
        (&ids[1], "off", 20, 1, "Off", "off"),
        (&ids[2], "off", 21, 1, "Off", "off"),
        (&ids[5], "on", 30, 2, "On", "on"),
    ] {
        commands.lock().unwrap().clear();
        let (status, body) = call(&app, "POST", &switch(id, action), None).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["state"], state);
        assert_eq!(
            sent(&commands),
            [
                json!({ "node_id": node, "endpoint_id": endpoint, "cluster_id": 6,
                     "command_name": command, "payload": {} })
            ]
        );
    }
    let (_, device) = call(&app, "GET", &format!("/api/devices/{}", ids[1]), None).await;
    assert_eq!(device["on"], false);
    let (_, device) = call(&app, "GET", &format!("/api/devices/{}", ids[5]), None).await;
    assert_eq!(device["on"], true);

    // No answer, sent again as a label's plugs are, or unavailable and so not sent to.
    commands.lock().unwrap().clear();
    let (status, body) = call(&app, "POST", &switch(&ids[3], "off"), None).await;
    assert_eq!(
        (status, &body["state"], &body["reason"]),
        (StatusCode::OK, &json!("no_response"), &json!("no_answer"))
    );
    assert_eq!(sent(&commands).len(), 2);
    commands.lock().unwrap().clear();
    let (status, body) = call(&app, "POST", &switch(&ids[4], "off"), None).await;
    assert_eq!(
        (status, &body["state"]),
        (StatusCode::OK, &json!("no_response"))
    );
    assert_eq!(sent(&commands), Vec::<Value>::new());

    // A light, a hub without On/Off and one not connected are not switched here.
    for (id, error) in [
        (&ids[0], "not_switchable"),
        (&ids[7], "not_switchable"),
        (&unconnected["id"], "not_connected"),
    ] {
        let (status, body) = call(&app, "POST", &switch(id, "on"), None).await;
        assert_eq!(
            (status, body["error"].as_str()),
            (StatusCode::CONFLICT, Some(error)),
            "{body}"
        );
    }
    let (status, _) = call(&app, "POST", "/api/devices/999/on", None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(sent(&commands), Vec::<Value>::new());

    // All on, all off and the adjustment leave every plug alone.
    for action in ["on", "off"] {
        let (status, body) = call(&app, "POST", &format!("/api/lights/{action}"), None).await;
        assert_eq!(status, StatusCode::OK, "{body}");
    }
    home.adjust(NIGHT, "scheduled").await;
    let touched: Vec<_> = commands
        .lock()
        .unwrap()
        .iter()
        .map(|c| {
            c["node_id"]
                .as_u64()
                .or(c["args"]["node_id"].as_u64())
                .unwrap()
        })
        .collect();
    assert!(!touched.is_empty());
    assert!(touched.iter().all(|node| *node == 5), "{touched:?}");
}

async fn label_op(app: &Router, label: &Value, op: &str) -> (StatusCode, Value) {
    call(
        app,
        "POST",
        &format!("/api/labels/{}/{op}", label["id"]),
        None,
    )
    .await
}

fn device_results(body: &Value) -> Vec<(Value, Value, Value)> {
    body["devices"]
        .as_array()
        .unwrap()
        .iter()
        .map(|d| {
            (
                d["node_id"].clone(),
                d["endpoint"].clone(),
                d["result"].clone(),
            )
        })
        .collect()
}

#[tokio::test]
#[allow(clippy::too_many_lines, reason = "one scenario, step after step")]
async fn a_labels_on_off_and_toggle_reach_its_lights_and_plugs() {
    let (addr, commands, _) = fake_light_server(plug_nodes(), Fake::default()).await;
    let (db, sql) = ledger();
    let app = home_link::app(db, Some(format!("ws://{addr}/ws")));
    let mut devices = Vec::new();
    for (vendor, serial) in [
        ("Tapo", TAPO),
        ("Plugco", "plug-a"),
        ("Plugco", "plug-b"),
        ("Hubco", "plug-e"),
        ("Hubco", "sensor"),
        ("Plugco", "gone"),
    ] {
        devices.push(
            add_device(
                &app,
                &sql,
                json!({ "vendor": vendor, "serial_number": serial }),
            )
            .await,
        );
    }
    let mixed = create_label(&app, json!({ "name": "mixed" })).await;
    let razor = create_label(&app, json!({ "name": "razor" })).await;
    for device in [&devices[0], &devices[3], &devices[4], &devices[5]] {
        assert_eq!(assign(&app, device, &[&mixed]).await.0, StatusCode::OK);
    }
    assert_eq!(assign(&app, &devices[1], &[&razor]).await.0, StatusCode::OK);

    // The light and the bridged plug; the sensor has no On/Off, the other plugs are not under it.
    let (status, body) = label_op(&app, &mixed, "on").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        (
            &body["label"],
            &body["action"],
            &body["on"],
            &body["boosted"]
        ),
        (&json!("mixed"), &json!("on"), &json!(true), &json!(false))
    );
    assert_eq!(
        (
            &body["switched"],
            &body["no_response"],
            &body["failed"],
            &body["missing"]
        ),
        (&json!(2), &json!(0), &json!(0), &json!(1))
    );
    assert_eq!(
        device_results(&body),
        [
            (json!(5), json!(1), json!("switched")),
            (json!(30), json!(2), json!("switched")),
        ]
    );
    assert_eq!(body["missing_devices"][0]["id"], devices[5]["id"]);
    assert_eq!(
        switches(&commands),
        [
            (json!(5), json!(1), json!("On")),
            (json!(30), json!(2), json!("On"))
        ]
    );

    commands.lock().unwrap().clear();
    let (_, body) = label_op(&app, &mixed, "off").await;
    assert_eq!(
        (&body["action"], &body["on"]),
        (&json!("off"), &json!(false))
    );
    assert_eq!(
        switches(&commands),
        [
            (json!(5), json!(1), json!("Off")),
            (json!(30), json!(2), json!("Off"))
        ]
    );

    // A toggle switches to the other state.
    for (action, command) in [("on", "On"), ("off", "Off")] {
        commands.lock().unwrap().clear();
        let (status, body) = label_op(&app, &mixed, "toggle").await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["action"], action);
        assert_eq!(
            switches(&commands),
            [
                (json!(5), json!(1), json!(command)),
                (json!(30), json!(2), json!(command))
            ]
        );
    }
    commands.lock().unwrap().clear();
    let (_, body) = label_op(&app, &razor, "toggle").await;
    assert_eq!(
        (&body["action"], &body["switched"]),
        (&json!("on"), &json!(1))
    );
    assert_eq!(switches(&commands), [(json!(20), json!(1), json!("On"))]);
    let (_, labels) = call(&app, "GET", "/api/labels", None).await;
    let label_states: Vec<_> = labels
        .as_array()
        .unwrap()
        .iter()
        .map(|l| l["on"].clone())
        .collect();
    assert_eq!(label_states, [json!(false), json!(true)]);

    // Unknown labels, labels without devices and with only ignored ones.
    commands.lock().unwrap().clear();
    let (status, error) = call(&app, "POST", "/api/labels/999/on", None).await;
    assert_eq!(
        (status, &error["error"]),
        (StatusCode::NOT_FOUND, &json!("label_not_found"))
    );
    let empty = create_label(&app, json!({ "name": "empty" })).await;
    for op in ["on", "off", "toggle"] {
        let (status, error) = label_op(&app, &empty, op).await;
        assert_eq!(
            (status, &error["error"]),
            (
                StatusCode::UNPROCESSABLE_ENTITY,
                &json!("label_has_no_devices")
            )
        );
    }
    ignore(&app, &[devices[1]["id"].as_i64().unwrap()]).await;
    let (status, _) = label_op(&app, &razor, "off").await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(
        commands
            .lock()
            .unwrap()
            .iter()
            .filter(|c| c["cluster_id"] == 6)
            .count(),
        0
    );
}

#[tokio::test]
async fn only_the_lights_of_an_auto_label_are_adjusted() {
    let (addr, commands, _) = fake_light_server(tuning_nodes(), Fake::default()).await;
    let (db, sql) = ledger();
    let home =
        home_link::Home::new(db, Some(format!("ws://{addr}/ws"))).with_config(lights_config());
    let app = home.router();
    let ambient = create_label(&app, json!({ "name": "ambient", "auto": true })).await;
    let manual = create_label(&app, json!({ "name": "hallway" })).await;
    let game = create_label(
        &app,
        json!({ "name": "game", "override_level": 203, "override_kelvin": 5000 }),
    )
    .await;
    let mut devices = Vec::new();
    for (vendor, serial) in TUNING_LIGHTS {
        devices.push(
            add_device(
                &app,
                &sql,
                json!({ "vendor": vendor, "serial_number": serial }),
            )
            .await,
        );
    }
    // The T2 that is on under ambient and game; the Tapo that is on under the label
    // without auto; the plain light unlabelled.
    assert_eq!(
        assign(&app, &devices[1], &[&ambient, &game]).await.0,
        StatusCode::OK
    );
    assert_eq!(
        assign(&app, &devices[2], &[&manual]).await.0,
        StatusCode::OK
    );

    home.adjust(NIGHT, "scheduled").await;
    assert_eq!(reads(&commands), [(json!(1), json!(["3/6/0"]))]);
    assert_eq!(
        sent_values(&commands),
        [
            (json!(1), json!(3), json!(102)),
            (json!(1), json!(3), json!(333))
        ]
    );
    let (_, body) = call(&app, "GET", "/api/lights/schedule", None).await;
    assert_eq!(
        decisions(&body["runs"][0]),
        [
            (json!(1), json!(2), json!("manual")),
            (json!(1), json!(3), json!("sent")),
            (json!(5), json!(1), json!("manual")),
            (json!(6), json!(1), json!("manual")),
            (json!(16), json!(1), json!("manual")),
            (json!(30), json!(1), json!("manual")),
        ]
    );
    assert_eq!(
        body["runs"][0]["lights"][1]["labels"],
        json!(["ambient", "game"])
    );
}

/// A home over `tuning_nodes` at `clock`: the T2 (1/3, on) under the auto "ambient" and
/// "game" (80%, 5000 K), the first Tapo (5/1, on) under "game" alone and the desk Tapo
/// (6/1, off) under "work" (100%, 5000 K).
async fn override_home(
    addr: SocketAddr,
    clock: fn() -> i64,
) -> (home_link::Home, Router, [Value; 3]) {
    let (db, sql) = ledger();
    let home = home_link::Home::new(db, Some(format!("ws://{addr}/ws")))
        .with_clock(clock)
        .with_config(lights_config());
    let app = home.router();
    let ambient = create_label(&app, json!({ "name": "ambient", "auto": true })).await;
    let game = create_label(
        &app,
        json!({ "name": "game", "override_level": 203, "override_kelvin": 5000 }),
    )
    .await;
    let work = create_label(
        &app,
        json!({ "name": "work", "override_level": 254, "override_kelvin": 5000 }),
    )
    .await;
    for (serial, labels) in [
        ("t2-b", vec![&ambient, &game]),
        (TAPO, vec![&game]),
        ("tapo-desk", vec![&work]),
    ] {
        let vendor = if serial == "t2-b" { "Aqara" } else { "Tapo" };
        let device = add_device(
            &app,
            &sql,
            json!({ "vendor": vendor, "serial_number": serial }),
        )
        .await;
        assert_eq!(assign(&app, &device, &labels).await.0, StatusCode::OK);
    }
    (home, app, [ambient, game, work])
}

#[tokio::test]
async fn an_override_label_lights_at_its_values_and_is_not_adjusted() {
    let (addr, commands, _) = fake_light_server(tuning_nodes(), Fake::default()).await;
    let (home, app, [_, _, work]) = override_home(addr, || AFTER_MIDNIGHT).await;

    let (status, body) = label_op(&app, &work, "on").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        (
            &body["action"],
            &body["on"],
            &body["boosted"],
            &body["switched"]
        ),
        (&json!("on"), &json!(true), &json!(true), &json!(1))
    );
    assert_eq!(switches(&commands), [(json!(6), json!(1), json!("On"))]);
    assert_eq!(
        tunings_of(&commands, 6, 1),
        [
            at_once("MoveToLevelWithOnOff", 8, 254),
            at_once("MoveToColorTemperature", 768, 200)
        ]
    );

    // The schedule leaves it at 100% after midnight; "all on" leaves it to its label.
    commands.lock().unwrap().clear();
    home.adjust(AFTER_MIDNIGHT, "scheduled").await;
    assert_eq!(tunings_of(&commands, 6, 1), []);
    let (_, body) = call(&app, "GET", "/api/lights/schedule", None).await;
    assert_eq!(decisions(&body["runs"][0])[3].2, "override");
    let (_, body) = call(&app, "POST", "/api/lights/on", None).await;
    assert!(!switches(&commands).contains(&(json!(6), json!(1), json!("On"))));
    assert_eq!(body["failed"], 0);
    assert_eq!(body["lights"][3]["result"], "override");

    // Pressed again it stops overriding; under no other label, the light goes off.
    commands.lock().unwrap().clear();
    let (_, body) = label_op(&app, &work, "toggle").await;
    assert_eq!(
        (
            &body["action"],
            &body["on"],
            &body["boosted"],
            &body["switched"]
        ),
        (&json!("release"), &json!(false), &json!(false), &json!(1))
    );
    assert_eq!(switches(&commands), [(json!(6), json!(1), json!("Off"))]);
    assert_eq!(tunings_of(&commands, 6, 1), []);

    // Its off goes off too, and "all on" still leaves it.
    label_op(&app, &work, "toggle").await;
    commands.lock().unwrap().clear();
    let (_, body) = label_op(&app, &work, "off").await;
    assert_eq!(
        (&body["action"], &body["boosted"]),
        (&json!("off"), &json!(false))
    );
    assert_eq!(switches(&commands), [(json!(6), json!(1), json!("Off"))]);
    let (_, body) = call(&app, "POST", "/api/lights/on", None).await;
    assert_eq!(body["lights"][3]["result"], "override");
}

#[tokio::test]
async fn a_released_override_returns_each_light_to_what_its_other_labels_say() {
    let (addr, commands, _) = fake_light_server(tuning_nodes(), Fake::default()).await;
    let (home, app, [ambient, game, _]) = override_home(addr, || AFTER_MIDNIGHT).await;

    let (_, body) = label_op(&app, &game, "toggle").await;
    assert_eq!(
        (&body["action"], &body["boosted"]),
        (&json!("on"), &json!(true))
    );
    for (node, endpoint) in [(1, 3), (5, 1)] {
        assert_eq!(
            tunings_of(&commands, node, endpoint),
            [
                at_once("MoveToLevelWithOnOff", 8, 203),
                at_once("MoveToColorTemperature", 768, 200)
            ]
        );
    }
    commands.lock().unwrap().clear();
    home.adjust(AFTER_MIDNIGHT, "scheduled").await;
    assert_eq!(tunings(&commands), []);

    // The T2 is under ambient, which is on: back at once to half the night's level.
    // The Tapo is under no other label: off.
    let (_, body) = label_op(&app, &game, "toggle").await;
    assert_eq!(
        (&body["action"], &body["boosted"], &body["switched"]),
        (&json!("release"), &json!(false), &json!(2))
    );
    assert_eq!(switches(&commands), [(json!(5), json!(1), json!("Off"))]);
    assert_eq!(tunings_of(&commands, 1, 3), released(51, 333));

    // Room's off ends game's override of the T2 too.
    label_op(&app, &game, "on").await;
    commands.lock().unwrap().clear();
    let (_, body) = label_op(&app, &ambient, "off").await;
    assert_eq!(body["switched"], 1);
    assert_eq!(switches(&commands), [(json!(1), json!(3), json!("Off"))]);
    let (_, labels) = call(&app, "GET", "/api/labels", None).await;
    assert_eq!(boosted(&labels)[1], (json!("game"), json!(false)));

    // With ambient off, a released T2 goes off.
    label_op(&app, &game, "on").await;
    commands.lock().unwrap().clear();
    label_op(&app, &game, "toggle").await;
    let off: Vec<_> = switches(&commands)
        .into_iter()
        .map(|s| (s.0, s.2))
        .collect();
    assert_eq!(off, [(json!(1), json!("Off")), (json!(5), json!("Off"))]);
}

#[tokio::test]
async fn a_toggle_goes_the_way_its_presser_saw_the_label() {
    let (addr, commands, _) = fake_light_server(tuning_nodes(), Fake::default()).await;
    let (_home, app, [ambient, game, _]) = override_home(addr, || AFTER_MIDNIGHT).await;
    let toggle = |label: &Value, body: Value| {
        let uri = format!("/api/labels/{}/toggle", label["id"]);
        let app = app.clone();
        async move { call(&app, "POST", &uri, Some(body)).await }
    };
    let sent = || -> Vec<Value> {
        let sent = switches(&commands).into_iter().map(|s| s.2).collect();
        commands.lock().unwrap().clear();
        sent
    };

    // Room's off ended game's override, as a routine does: a button drawn before still reads
    // game as on. Pressed as on, it goes off and lights nothing.
    label_op(&app, &game, "on").await;
    label_op(&app, &ambient, "off").await;
    sent();
    let (status, body) = toggle(&game, json!({ "from": true })).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        (&body["action"], &body["on"]),
        (&json!("release"), &json!(false))
    );
    assert_eq!(sent(), [json!("Off"), json!("Off")]);

    // Pressed as off while it is on, it stays on.
    label_op(&app, &game, "on").await;
    sent();
    let (_, body) = toggle(&game, json!({ "from": false })).await;
    assert_eq!((&body["action"], &body["on"]), (&json!("on"), &json!(true)));
    assert_eq!(sent(), [json!("On"), json!("On")]);

    // A label without an override pressed as on goes off, whatever it was.
    label_op(&app, &ambient, "off").await;
    sent();
    let (_, body) = toggle(&ambient, json!({ "from": true })).await;
    assert_eq!(
        (&body["action"], &body["on"]),
        (&json!("off"), &json!(false))
    );
    assert_eq!(sent(), [json!("Off")]);

    // With nothing seen, the label's own state decides, as before.
    let (_, body) = toggle(&ambient, json!({})).await;
    assert_eq!(body["action"], "on");
    let (_, body) = label_op(&app, &ambient, "toggle").await;
    assert_eq!(body["action"], "off");

    for wrong in [
        json!({ "from": "on" }),
        json!({ "from": null }),
        json!({ "seen": true }),
        json!([true]),
    ] {
        let (status, body) = toggle(&ambient, wrong.clone()).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{wrong}");
        assert_eq!(body["error"], "invalid_toggle", "{wrong}");
    }
}

#[tokio::test]
async fn an_override_that_reaches_no_light_is_not_kept() {
    let fake = Fake {
        silent: vec![(6, 1)],
        ..Fake::default()
    };
    let (addr, _, _) = fake_light_server(tuning_nodes(), fake).await;
    let (_, app, [_, _, work]) = override_home(addr, || NIGHT).await;
    let (status, body) = label_op(&app, &work, "on").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        (
            &body["on"],
            &body["boosted"],
            &body["switched"],
            &body["no_response"]
        ),
        (&Value::Null, &json!(false), &json!(0), &json!(1))
    );
}

/// Takes every TCP connection and passes it on to `behind` while fewer than `allowed` have
/// been taken; the rest are held unanswered. Returns the address, how many were taken, and `allowed`.
async fn gated(behind: SocketAddr) -> (SocketAddr, Arc<AtomicUsize>, Arc<AtomicUsize>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (taken, allowed) = (
        Arc::new(AtomicUsize::new(0)),
        Arc::new(AtomicUsize::new(usize::MAX)),
    );
    let (count, limit) = (taken.clone(), allowed.clone());
    tokio::spawn(async move {
        let mut held = Vec::new();
        loop {
            let (mut stream, _) = listener.accept().await.unwrap();
            if count.fetch_add(1, Ordering::SeqCst) < limit.load(Ordering::SeqCst) {
                tokio::spawn(async move {
                    let mut upstream = tokio::net::TcpStream::connect(behind).await.unwrap();
                    let _ = tokio::io::copy_bidirectional(&mut stream, &mut upstream).await;
                });
            } else {
                held.push(stream);
            }
        }
    });
    (addr, taken, allowed)
}

/// Each label's name and whether it is on, as `GET /api/labels` shows them.
async fn label_states(app: &Router) -> Vec<(Value, Value)> {
    let (_, labels) = call(app, "GET", "/api/labels", None).await;
    labels
        .as_array()
        .unwrap()
        .iter()
        .map(|l| (l["name"].clone(), l["on"].clone()))
        .collect()
}

#[tokio::test]
async fn a_label_switched_on_stays_on_when_its_values_cannot_be_sent() {
    let (behind, commands, _) = fake_light_server(tuning_nodes(), Fake::default()).await;
    let (addr, taken, allowed) = gated(behind).await;
    let (_, app, [_, _, work]) = override_home(addr, || NIGHT).await;
    // The switch's connection goes through; the next, to send the label's values, hangs.
    allowed.store(taken.load(Ordering::SeqCst) + 1, Ordering::SeqCst);

    let (status, body) = within("label on", HUNG_WITHIN, label_op(&app, &work, "on")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(switches(&commands), [(json!(6), json!(1), json!("On"))]);
    assert_eq!(
        (&body["on"], &body["boosted"]),
        (&json!(true), &json!(true))
    );
    let desk: Vec<_> = body["devices"]
        .as_array()
        .unwrap()
        .iter()
        .map(|d| {
            (
                d["node_id"].clone(),
                d["result"].clone(),
                d["reason"].clone(),
            )
        })
        .collect();
    assert_eq!(desk, [(json!(6), json!("failed"), json!("server_error"))]);
    assert!(
        body["devices"][0]["details"]
            .as_str()
            .is_some_and(|d| d.contains("matterjs-server")),
        "{body}"
    );
    assert_eq!(label_states(&app).await[2], (json!("work"), json!(true)));
}

#[tokio::test]
async fn labels_keep_their_state_when_their_lights_miss_the_switch() {
    // The T2, alone under ambient and also under game, never answers.
    let fake = Fake {
        silent: vec![(1, 3)],
        ..Fake::default()
    };
    let (addr, commands, _) = fake_light_server(tuning_nodes(), fake).await;
    let (_, app, _) = override_home(addr, || NIGHT).await;
    let (status, _) = call(&app, "POST", "/api/lights/on", None).await;
    assert_eq!(status, StatusCode::OK);
    // ambient's only light missed On: it stays as it was.
    assert_eq!(
        label_states(&app).await,
        [
            (json!("ambient"), Value::Null),
            (json!("game"), Value::Null),
            (json!("work"), Value::Null)
        ]
    );
    for label in ["game", "work"] {
        let (_, labels) = call(&app, "GET", "/api/labels", None).await;
        let id = labels
            .as_array()
            .unwrap()
            .iter()
            .find(|l| l["name"] == label)
            .unwrap()["id"]
            .clone();
        let (status, body) = label_op(&app, &json!({ "id": id }), "on").await;
        assert_eq!(status, StatusCode::OK, "{body}");
    }
    commands.lock().unwrap().clear();

    let (status, body) = call(&app, "POST", "/api/lights/off", None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(switches(&commands).contains(&(json!(1), json!(3), json!("Off"))));
    // game's Tapo and work's desk light went off; nothing reached game's or ambient's T2,
    // but game has a light that did.
    assert_eq!(
        label_states(&app).await,
        [
            (json!("ambient"), Value::Null),
            (json!("game"), json!(false)),
            (json!("work"), json!(false))
        ]
    );
}

#[tokio::test]
async fn labels_keep_their_state_when_matterjs_server_cannot_be_reached() {
    let (behind, _, _) = fake_light_server(tuning_nodes(), Fake::default()).await;
    let (addr, taken, allowed) = gated(behind).await;
    let (_, app, [ambient, game, _]) = override_home(addr, || NIGHT).await;
    assert_eq!(label_op(&app, &ambient, "on").await.0, StatusCode::OK);
    assert_eq!(label_op(&app, &game, "on").await.0, StatusCode::OK);
    let before = label_states(&app).await;
    assert_eq!(before[0], (json!("ambient"), json!(true)));
    allowed.store(taken.load(Ordering::SeqCst), Ordering::SeqCst);

    for (method, uri) in [
        ("POST", "/api/lights/off".to_owned()),
        ("POST", "/api/lights/on".to_owned()),
        ("POST", format!("/api/labels/{}/off", ambient["id"])),
        ("POST", format!("/api/labels/{}/toggle", game["id"])),
    ] {
        let (status, body) = within(&uri, HUNG_WITHIN, call(&app, method, &uri, None)).await;
        assert_eq!(status, StatusCode::BAD_GATEWAY, "{uri} {body}");
        assert_eq!(label_states(&app).await, before, "{uri}");
    }
}

#[tokio::test]
async fn an_auto_labels_on_waits_on_a_silent_light_once_only() {
    // The T2 is available but answers neither commands nor reads.
    let fake = Fake {
        silent: vec![(1, 3)],
        silent_reads: vec![(1, 3)],
        ..Fake::default()
    };
    let (addr, commands, _) = fake_light_server(tuning_nodes(), fake).await;
    let (_, app, _) = auto_home(addr, Some(|| NIGHT)).await;
    let (_, labels) = call(&app, "GET", "/api/labels", None).await;
    let started = std::time::Instant::now();
    let (status, body) = label_op(&app, &labels[0], "on").await;
    let took = started.elapsed();
    assert_eq!(status, StatusCode::OK, "{body}");
    // The switch's window, without another wait to read the light that missed it.
    assert!(took < Duration::from_secs(4), "{took:?}");
    assert!(
        !reads(&commands).iter().any(|(node, _)| *node == 1),
        "{:?}",
        reads(&commands)
    );
    // The lights that went on got the night's values at once.
    assert_eq!(
        values_sent(&commands, 5, 1),
        [(json!(8), json!(102)), (json!(768), json!(333))]
    );
}

#[tokio::test]
async fn a_release_does_not_count_a_light_another_override_holds_as_switched() {
    let (addr, commands, _) = fake_light_server(tuning_nodes(), Fake::default()).await;
    let (_, app, [_, game, work]) = override_home(addr, || NIGHT).await;
    // The Tapo is under game and work alike.
    let (_, devices) = call(&app, "GET", "/api/devices", None).await;
    let tapo = devices
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["serial_number"] == TAPO)
        .unwrap()
        .clone();
    assert_eq!(assign(&app, &tapo, &[&game, &work]).await.0, StatusCode::OK);
    label_op(&app, &game, "on").await;
    label_op(&app, &work, "on").await;
    commands.lock().unwrap().clear();

    let (status, body) = label_op(&app, &game, "toggle").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["action"], "release");
    let tapo_result = body["devices"]
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["node_id"] == 5)
        .unwrap()["result"]
        .clone();
    assert_eq!(tapo_result, "override", "{body}");
    assert_eq!(tunings_of(&commands, 5, 1), []);
    assert!(!switches(&commands).iter().any(|s| s.0 == 5));
}

/// 2026-10-06 00:00 in Tokyo.
const MIDNIGHT: i64 = NIGHT + 3600;

#[tokio::test]
async fn schedules_switch_a_label_at_their_times_across_midnight() {
    let (addr, commands, _) = fake_light_server(plug_nodes(), Fake::default()).await;
    let (db, sql) = ledger();
    let home =
        home_link::Home::new(db, Some(format!("ws://{addr}/ws"))).with_config(config_from_yaml(
            r#"
schedules:
  - at: "00:00"
    on: razor
  - at: "05:00"
    off: razor
  - at: "23:30"
    on: night
  - at: "01:00"
    off: night
"#,
        ));
    let app = home.router();
    let razor = create_label(&app, json!({ "name": "razor" })).await;
    assert_eq!(
        razor["schedule"],
        json!([{ "time": "00:00", "on": true }, { "time": "05:00", "on": false }])
    );
    let night = create_label(&app, json!({ "name": "night" })).await;
    assert_eq!(
        night["schedule"],
        json!([{ "time": "01:00", "on": false }, { "time": "23:30", "on": true }])
    );
    for (vendor, serial, label) in [("Plugco", "plug-a", &razor), ("Tapo", TAPO, &night)] {
        let device = add_device(
            &app,
            &sql,
            json!({ "vendor": vendor, "serial_number": serial }),
        )
        .await;
        assert_eq!(assign(&app, &device, &[label]).await.0, StatusCode::OK);
    }

    let minute = |h: i64, m: i64| MIDNIGHT + h * 3600 + m * 60 - if h >= 12 { 86_400 } else { 0 };
    for (at, sent) in [
        (minute(23, 0), vec![]),
        (minute(23, 29), vec![]),
        (minute(23, 30), vec![(json!(5), json!(1), json!("On"))]),
        (minute(0, 0), vec![(json!(20), json!(1), json!("On"))]),
        (minute(0, 30), vec![]),
        (minute(1, 0), vec![(json!(5), json!(1), json!("Off"))]),
        (minute(4, 59), vec![]),
        (minute(5, 0), vec![(json!(20), json!(1), json!("Off"))]),
        (minute(5, 0) + 30, vec![]),
        (minute(12, 0) + 86_400, vec![]),
    ] {
        commands.lock().unwrap().clear();
        home.run_schedules(at).await;
        assert_eq!(switches(&commands), sent, "{}", at - MIDNIGHT);
    }
    let (_, labels) = call(&app, "GET", "/api/labels", None).await;
    assert_eq!(labels[0]["on"], false);
}

#[tokio::test]
async fn a_schedule_due_while_home_link_was_restarting_runs_once_it_is_back() {
    let (addr, commands, _) = fake_light_server(plug_nodes(), Fake::default()).await;
    let scratch = Scratch::new("restart");
    let path = scratch.path().join("home-link.db");
    let config = config_from_yaml("schedules:\n  - at: \"23:30\"\n    on: plug\n");
    let open = || {
        home_link::Home::new(
            home_link::open_db(path.to_str().unwrap()).unwrap(),
            Some(format!("ws://{addr}/ws")),
        )
        .with_config(config.clone())
    };
    let home = open();
    let app = home.router();
    let sql = home_link::open_db(path.to_str().unwrap()).unwrap();
    let plug = create_label(&app, json!({ "name": "plug" })).await;
    let device = add_device(
        &app,
        &sql,
        json!({ "vendor": "Plugco", "serial_number": "plug-a" }),
    )
    .await;
    assert_eq!(assign(&app, &device, &[&plug]).await.0, StatusCode::OK);
    let minute = |h: i64, m: i64| MIDNIGHT - 86_400 + h * 3600 + m * 60;
    let on = || {
        switches(&commands)
            .iter()
            .filter(|s| **s == (json!(20), json!(1), json!("On")))
            .count()
    };

    // Started first at 23:30:20 with no minute kept, it waits for the next minute, as before.
    home.start_schedules(minute(23, 30) + 20).await;
    assert_eq!(on(), 0);

    // Stopped after 23:29, as for an update, and started again at 23:31.
    let day = 86_400;
    home.run_schedules(minute(23, 29) + day).await;
    drop((home, app));
    let home = open();
    home.start_schedules(minute(23, 31) + day).await;
    assert_eq!(on(), 1);
    // Started again within the same minute, it does not send the schedule twice.
    drop(home);
    open().start_schedules(minute(23, 31) + day + 30).await;
    assert_eq!(on(), 1);

    // Stopped for eleven minutes, the schedule is left for the next day.
    open().run_schedules(minute(23, 29) + 2 * day).await;
    open().start_schedules(minute(23, 40) + 2 * day).await;
    assert_eq!(on(), 1);
}

#[tokio::test]
async fn a_restart_while_a_schedule_is_sent_again_does_not_send_it_twice() {
    // The Tapo never answers, so the schedule is sent again after a long wait.
    let fake = Fake {
        silent: vec![(5, 1)],
        ..Fake::default()
    };
    let (addr, commands, _) = fake_light_server(plug_nodes(), fake).await;
    let scratch = Scratch::new("resend");
    let path = scratch.path().join("home-link.db");
    let config = config_from_yaml("schedules:\n  - at: \"23:30\"\n    on: both\n");
    let open = || {
        home_link::Home::new(
            home_link::open_db(path.to_str().unwrap()).unwrap(),
            Some(format!("ws://{addr}/ws")),
        )
        .with_config(config.clone())
        .with_schedule_retry(Duration::from_mins(1))
    };
    let home = open();
    let app = home.router();
    let sql = home_link::open_db(path.to_str().unwrap()).unwrap();
    let both = create_label(&app, json!({ "name": "both" })).await;
    for (vendor, serial) in [("Tapo", TAPO), ("Plugco", "plug-a")] {
        let device = add_device(
            &app,
            &sql,
            json!({ "vendor": vendor, "serial_number": serial }),
        )
        .await;
        assert_eq!(assign(&app, &device, &[&both]).await.0, StatusCode::OK);
    }
    let minute = |h: i64, m: i64| MIDNIGHT - 86_400 + h * 3600 + m * 60;
    let plug_ons = || {
        switches(&commands)
            .iter()
            .filter(|s| **s == (json!(20), json!(1), json!("On")))
            .count()
    };
    home.run_schedules(minute(23, 29)).await;

    // Stopped half a second into the first send: started again, it sends the schedule.
    let running = tokio::spawn({
        let home = home.clone();
        async move { home.run_schedules(minute(23, 30)).await }
    });
    tokio::time::sleep(Duration::from_millis(500)).await;
    running.abort();
    drop((home, app));
    let home = open();
    let running = tokio::spawn({
        let home = home.clone();
        async move { home.run_schedules(minute(23, 31)).await }
    });
    // Stopped while waiting to send again: started again, it does not send the schedule twice.
    tokio::time::sleep(Duration::from_secs(4)).await;
    assert_eq!(plug_ons(), 2, "sent before the stop and again after it");
    running.abort();
    drop(home);
    open().run_schedules(minute(23, 32)).await;
    assert_eq!(plug_ons(), 2);
}

#[tokio::test]
async fn schedules_of_missed_minutes_run_and_devices_that_missed_are_sent_again() {
    // The Tapo leaves both sends of the first switch unanswered.
    let fake = Fake {
        silent_for: vec![((5, 1), 2)],
        ..Fake::default()
    };
    let (addr, commands, _) = fake_light_server(plug_nodes(), fake).await;
    let (db, sql) = ledger();
    let home = home_link::Home::new(db, Some(format!("ws://{addr}/ws")))
        .with_config(config_from_yaml(
            "schedules:\n  - at: \"23:30\"\n    on: both\n  - at: \"23:31\"\n    on: plug\n",
        ))
        .with_schedule_retry(Duration::from_millis(200));
    let app = home.router();
    let both = create_label(&app, json!({ "name": "both" })).await;
    let plug = create_label(&app, json!({ "name": "plug" })).await;
    for (vendor, serial, label) in [
        ("Tapo", TAPO, &both),
        ("Plugco", "plug-a", &both),
        ("Plugco", "plug-c", &plug),
    ] {
        let device = add_device(
            &app,
            &sql,
            json!({ "vendor": vendor, "serial_number": serial }),
        )
        .await;
        assert_eq!(assign(&app, &device, &[label]).await.0, StatusCode::OK);
    }
    let minute = |h: i64, m: i64| MIDNIGHT - 86_400 + h * 3600 + m * 60;
    home.run_schedules(minute(23, 29)).await;
    // The minutes of 23:30 and 23:31 went by while another run held on: both run at 23:32.
    home.run_schedules(minute(23, 32)).await;
    let ons = |node: u64| {
        switches(&commands)
            .iter()
            .filter(|s| **s == (json!(node), json!(1), json!("On")))
            .count()
    };
    // The Tapo answered the send again; the plug that answered was not sent it twice.
    assert_eq!((ons(5), ons(20), ons(22)), (3, 1, 1));
    assert_eq!(
        label_states(&app).await,
        [(json!("both"), json!(true)), (json!("plug"), json!(true))]
    );
}

#[test]
fn opening_a_v0_1_36_ledger_keeps_its_labels_and_how_its_lights_behave() {
    let scratch = Scratch::new("v8");
    let path = scratch.path().join("home-link.db");
    v0_1_36_ledger(&path);
    for _ in 0..2 {
        let db = home_link::open_db(path.to_str().unwrap()).unwrap();
        // Each label lights at its day's values, the dedicated one at its own;
        // every light outside a dedicated label is under the new auto label.
        assert_eq!(
            label_rows(&db),
            [
                (1, "キッチン".into(), false, Some(203), Some(5000)),
                (2, "作業".into(), false, Some(230), Some(5000)),
                (3, "仕事用デスク".into(), false, Some(254), Some(5000)),
                (4, "自動調光".into(), true, None, None),
            ]
        );
        assert_eq!(
            assignments(&db),
            [(1, vec![1, 2, 4]), (2, vec![4]), (3, vec![3]), (4, vec![4])]
        );
        let states: Vec<Option<bool>> = db
            .prepare("SELECT \"on\" FROM labels ORDER BY id")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        // 作業 was boosted; "all on" was pressed last.
        assert_eq!(states, [None, Some(true), None, Some(true)]);
        let intent: i64 = db
            .query_row(
                "SELECT count(*) FROM settings WHERE key = 'lights_intent'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(intent, 0);
    }
}

/// A v0.1.36 (`user_version` 8) ledger with the schedule on and "all on" pressed last:
/// the T2 (t2-b) under キッチン (night 76, 2700 K) and the boosted 作業 (day 230),
/// the Tapo unlabelled, the desk Tapo under the dedicated 仕事用デスク (254, 5000 K)
/// and a plug unlabelled.
fn v0_1_36_ledger(path: &std::path::Path) {
    let old = rusqlite::Connection::open(path).unwrap();
    old.execute_batch(&format!(
        "CREATE TABLE rooms (id INTEGER PRIMARY KEY, name TEXT NOT NULL UNIQUE);
        CREATE TABLE settings (key TEXT PRIMARY KEY, value TEXT NOT NULL);
        CREATE TABLE labels (
            id INTEGER PRIMARY KEY,
            name TEXT NOT NULL UNIQUE,
            day_level INTEGER,
            night_level INTEGER,
            cool_kelvin INTEGER,
            warm_kelvin INTEGER
        , boost TEXT, dedicated INTEGER NOT NULL DEFAULT 0);
        CREATE TABLE device_labels (
            device_id INTEGER NOT NULL REFERENCES devices(id) ON DELETE CASCADE,
            label_id INTEGER NOT NULL REFERENCES labels(id) ON DELETE CASCADE,
            PRIMARY KEY (device_id, label_id)
        );
        CREATE TABLE wifi_networks (
            id INTEGER PRIMARY KEY,
            ssid TEXT NOT NULL UNIQUE,
            password TEXT NOT NULL,
            for_devices INTEGER NOT NULL DEFAULT 0
        );
        CREATE TABLE \"devices\" (
            id INTEGER PRIMARY KEY,
            room_id INTEGER REFERENCES rooms(id) ON DELETE RESTRICT,
            qr_payload TEXT UNIQUE,
            vendor TEXT,
            serial_number TEXT,
            mac TEXT UNIQUE,
            name TEXT NOT NULL DEFAULT '',
            created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%SZ', 'now')),
            ignored INTEGER NOT NULL DEFAULT 0,
            vendor_id INTEGER,
            product_id INTEGER,
            UNIQUE (vendor, serial_number),
            CHECK (qr_payload IS NOT NULL OR serial_number IS NOT NULL)
        );
        PRAGMA user_version = 8;
        INSERT INTO settings VALUES ('light_schedule', '{{\"enabled\":true}}'),
            ('lights_intent', '{{\"action\":\"on\",\"at\":\"2026-10-05T21:00:00+09:00\"}}');
        INSERT INTO labels (id, name, night_level, warm_kelvin, day_level, boost, dedicated) VALUES
            (1, 'キッチン', 76, 2700, NULL, NULL, 0),
            (2, '作業', NULL, NULL, 230, '[]', 0),
            (3, '仕事用デスク', NULL, NULL, 254, NULL, 1);
        UPDATE labels SET cool_kelvin = 5000 WHERE id = 3;
        INSERT INTO devices (id, vendor, serial_number, name) VALUES
            (1, 'Aqara', 't2-b', 'キッチン1'), (2, 'Tapo', '{TAPO}', '読書灯'),
            (3, 'Tapo', 'tapo-desk', 'デスク'), (4, 'Plugco', 'plug-a', '');
        INSERT INTO device_labels VALUES (1, 1), (1, 2), (3, 3);"
    ))
    .unwrap();
}

#[tokio::test]
#[allow(clippy::too_many_lines, reason = "one scenario, step after step")]
async fn after_the_update_the_v0_1_36_widgets_and_lights_behave_as_before() {
    let scratch = Scratch::new("v8-app");
    let path = scratch.path().join("home-link.db");
    v0_1_36_ledger(&path);
    let (addr, commands, _) = fake_light_server(tuning_nodes(), Fake::default()).await;
    let home = home_link::Home::new(
        home_link::open_db(path.to_str().unwrap()).unwrap(),
        Some(format!("ws://{addr}/ws")),
    )
    .with_clock(|| NIGHT)
    .with_config(lights_config());
    let app = home.router();

    // What the widget reads: each label's name and whether it is boosted.
    let (status, body) = call(&app, "GET", "/api/lights/schedule", None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        boosted(&body["labels"]),
        [
            (json!("キッチン"), json!(false)),
            (json!("作業"), json!(true)),
            (json!("仕事用デスク"), json!(false)),
            (json!("自動調光"), json!(false)),
        ]
    );
    let (_, labels) = call(&app, "GET", "/api/labels", None).await;
    assert_eq!(labels[2]["name"], "仕事用デスク");

    // The schedule still adjusts the Tapo; the T2 stays at 作業's values; the desk is left.
    home.adjust(NIGHT, "scheduled").await;
    assert_eq!(
        sent_values(&commands),
        [
            (json!(5), json!(1), json!(102)),
            (json!(5), json!(1), json!(333))
        ]
    );
    assert!(!reads(&commands).contains(&(json!(6), json!(["1/6/0"]))));

    // "All on" leaves the desk off and is not a failure; the plug is never touched.
    commands.lock().unwrap().clear();
    let (status, body) = call(&app, "POST", "/api/lights/on", None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!((&body["failed"], &body["switched"]), (&json!(0), &json!(3)));
    assert!(!switches(&commands).contains(&(json!(6), json!(1), json!("On"))));

    // 仕事 lights the desk at 100% and 5000 K, and puts it out again.
    commands.lock().unwrap().clear();
    let (status, body) = boost(&app, "仕事用デスク").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        (
            &body["label"],
            &body["action"],
            &body["boosted"],
            &body["switched"]
        ),
        (
            &json!("仕事用デスク"),
            &json!("boost"),
            &json!(true),
            &json!(1)
        )
    );
    assert_eq!(switches(&commands), [(json!(6), json!(1), json!("On"))]);
    assert_eq!(
        tunings_of(&commands, 6, 1),
        [
            at_once("MoveToLevelWithOnOff", 8, 254),
            at_once("MoveToColorTemperature", 768, 200)
        ]
    );
    commands.lock().unwrap().clear();
    home.adjust(AFTER_MIDNIGHT, "scheduled").await;
    assert_eq!(tunings_of(&commands, 6, 1), []);
    commands.lock().unwrap().clear();
    let (_, body) = boost(&app, "仕事用デスク").await;
    assert_eq!(
        (&body["action"], &body["boosted"]),
        (&json!("release"), &json!(false))
    );
    assert_eq!(switches(&commands), [(json!(6), json!(1), json!("Off"))]);

    // 作業 releases the T2 to the clock's values, as it is on under 自動調光.
    commands.lock().unwrap().clear();
    let (_, body) = boost(&app, "作業").await;
    assert_eq!(
        (&body["action"], &body["boosted"]),
        (&json!("release"), &json!(false))
    );
    assert_eq!(switches(&commands), []);
    assert_eq!(tunings_of(&commands, 1, 3), released(102, 333));
    commands.lock().unwrap().clear();
    let (_, body) = boost(&app, "作業").await;
    assert_eq!(
        (&body["action"], &body["boosted"]),
        (&json!("boost"), &json!(true))
    );
    assert_eq!(
        tunings_of(&commands, 1, 3),
        [
            at_once("MoveToLevelWithOnOff", 8, 230),
            at_once("MoveToColorTemperature", 768, 200)
        ]
    );

    // "All off" puts every light out, ends every boost and the adjustment.
    commands.lock().unwrap().clear();
    let (status, body) = call(&app, "POST", "/api/lights/off", None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(
        switches(&commands)
            .iter()
            .all(|s| s.2 == "Off" && s.0 != 20)
    );
    let (_, body) = call(&app, "GET", "/api/lights/schedule", None).await;
    assert!(boosted(&body["labels"]).iter().all(|(_, b)| b == false));
    commands.lock().unwrap().clear();
    home.adjust(NIGHT + 600, "scheduled").await;
    assert_eq!(tunings(&commands), []);

    // Unknown labels and bodies are refused as before.
    let (status, error) = boost(&app, "なし").await;
    assert_eq!(
        (status, &error["error"]),
        (StatusCode::NOT_FOUND, &json!("label_not_found"))
    );
    for bad in [
        json!({}),
        json!({ "label": 1 }),
        json!({ "label": "作業", "on": true }),
    ] {
        let (status, error) = call(&app, "POST", "/api/lights/boost", Some(bad.clone())).await;
        assert_eq!(
            (status, &error["error"]),
            (StatusCode::BAD_REQUEST, &json!("invalid_boost")),
            "{bad}"
        );
    }
    let empty = create_label(&app, json!({ "name": "空" })).await;
    assert_eq!(empty["boosted"], false);
    let (status, error) = boost(&app, "空").await;
    assert_eq!(
        (status, &error["error"]),
        (
            StatusCode::UNPROCESSABLE_ENTITY,
            &json!("label_has_no_lights")
        )
    );
}

/// Posts one JSON-RPC message to the MCP endpoint at `base`.
async fn mcp(client: &reqwest::Client, base: &str, message: Value) -> (u16, Value) {
    let response = client
        .post(format!("{base}/mcp"))
        .header("accept", "application/json, text/event-stream")
        .header("content-type", "application/json")
        .body(message.to_string())
        .send()
        .await
        .unwrap();
    let status = response.status().as_u16();
    let text = response.text().await.unwrap();
    (status, serde_json::from_str(&text).unwrap_or(Value::Null))
}

/// The JSON text a tool call answered, and whether it was an error.
fn tool_result(reply: &Value) -> (Value, bool) {
    let result = &reply["result"];
    let text = result["content"][0]["text"].as_str().unwrap();
    (
        serde_json::from_str(text).unwrap(),
        result["isError"] == true,
    )
}

#[tokio::test]
#[allow(clippy::too_many_lines, reason = "one scenario, step after step")]
async fn mcp_tools_manage_and_switch_labels_over_http() {
    let (addr, commands, _) = fake_light_server(plug_nodes(), Fake::default()).await;
    let (db, sql) = ledger();
    let home = home_link::Home::new(db, Some(format!("ws://{addr}/ws")));
    let plug = add_device(
        &home.router(),
        &sql,
        json!({ "vendor": "Plugco", "serial_number": "plug-a" }),
    )
    .await;
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let router = home.router();
    tokio::spawn(async move {
        axum::serve(
            listener,
            router.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await
        .unwrap();
    });
    let client = reqwest::Client::new();

    let (status, reply) = mcp(
        &client,
        &base,
        json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
            "protocolVersion": "2025-06-18", "capabilities": {},
            "clientInfo": { "name": "test", "version": "1" } } }),
    )
    .await;
    assert_eq!(status, 200, "{reply}");
    assert_eq!(reply["id"], 1);
    assert_eq!(reply["result"]["protocolVersion"], "2025-06-18");
    assert_eq!(reply["result"]["serverInfo"]["name"], "home-link");
    assert!(reply["result"]["capabilities"]["tools"].is_object());
    let (status, _) = mcp(
        &client,
        &base,
        json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }),
    )
    .await;
    assert_eq!(status, 202);

    let (_, reply) = mcp(
        &client,
        &base,
        json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list" }),
    )
    .await;
    let mut names: Vec<_> = reply["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| {
            assert_eq!(t["inputSchema"]["type"], "object", "{t}");
            t["name"].as_str().unwrap().to_owned()
        })
        .collect();
    names.sort();
    assert_eq!(
        names,
        [
            "create_label",
            "delete_label",
            "get_scenes",
            "label_off",
            "label_on",
            "label_toggle",
            "list_devices",
            "list_labels",
            "list_pcs",
            "run_scene",
            "set_device_labels",
            "sleep_pc",
            "update_label",
            "wake_pc",
        ]
    );

    let call_tool = |id: u64, name: &str, arguments: Value| {
        json!({ "jsonrpc": "2.0", "id": id, "method": "tools/call",
                "params": { "name": name, "arguments": arguments } })
    };
    let (_, reply) = mcp(
        &client,
        &base,
        call_tool(3, "create_label", json!({ "name": "razor" })),
    )
    .await;
    let (label, error) = tool_result(&reply);
    assert!(!error, "{label}");
    assert_eq!(label["name"], "razor");
    let (_, reply) = mcp(
        &client,
        &base,
        call_tool(
            4,
            "set_device_labels",
            json!({ "id": plug["id"], "label_ids": [label["id"]] }),
        ),
    )
    .await;
    let (device, error) = tool_result(&reply);
    assert!(!error, "{device}");
    assert_eq!(device["labels"][0]["name"], "razor");
    let (_, reply) = mcp(
        &client,
        &base,
        call_tool(
            5,
            "update_label",
            json!({ "id": label["id"], "name": "shaver" }),
        ),
    )
    .await;
    assert_eq!(tool_result(&reply).0["name"], "shaver");
    let (_, reply) = mcp(&client, &base, call_tool(6, "list_devices", json!({}))).await;
    assert_eq!(tool_result(&reply).0[0]["kind"], "plug");

    let (_, reply) = mcp(
        &client,
        &base,
        call_tool(7, "label_on", json!({ "id": label["id"] })),
    )
    .await;
    let (body, error) = tool_result(&reply);
    assert!(!error, "{body}");
    assert_eq!(body["switched"], 1);
    assert_eq!(switches(&commands), [(json!(20), json!(1), json!("On"))]);
    for (id, tool, command) in [(8, "label_toggle", "Off"), (9, "label_off", "Off")] {
        commands.lock().unwrap().clear();
        let (_, reply) = mcp(
            &client,
            &base,
            call_tool(id, tool, json!({ "id": label["id"] })),
        )
        .await;
        assert!(!tool_result(&reply).1);
        assert_eq!(switches(&commands), [(json!(20), json!(1), json!(command))]);
    }
    let (_, reply) = mcp(&client, &base, call_tool(10, "list_labels", json!({}))).await;
    assert_eq!(tool_result(&reply).0[0]["on"], false);

    // API errors come back as tool errors with the API's body.
    let (_, reply) = mcp(
        &client,
        &base,
        call_tool(11, "label_on", json!({ "id": 999 })),
    )
    .await;
    let (body, error) = tool_result(&reply);
    assert!(error);
    assert_eq!(body["error"], "label_not_found");
    let (_, reply) = mcp(
        &client,
        &base,
        call_tool(12, "delete_label", json!({ "id": label["id"] })),
    )
    .await;
    assert!(!tool_result(&reply).1);
    let (_, reply) = mcp(&client, &base, call_tool(13, "list_labels", json!({}))).await;
    assert_eq!(tool_result(&reply).0, json!([]));

    // Protocol errors.
    let (_, reply) = mcp(&client, &base, call_tool(14, "unlock_door", json!({}))).await;
    assert_eq!(reply["error"]["code"], -32602, "{reply}");
    let (_, reply) = mcp(&client, &base, call_tool(15, "label_on", json!({}))).await;
    assert_eq!(reply["error"]["code"], -32602, "{reply}");
    let (_, reply) = mcp(
        &client,
        &base,
        json!({ "jsonrpc": "2.0", "id": 16, "method": "resources/list" }),
    )
    .await;
    assert_eq!(reply["error"]["code"], -32601);
    let (_, reply) = mcp(
        &client,
        &base,
        json!({ "jsonrpc": "2.0", "id": 17, "method": "ping" }),
    )
    .await;
    assert_eq!(reply["result"], json!({}));
    let response = client
        .post(format!("{base}/mcp"))
        .body("{")
        .header("content-type", "application/json")
        .send()
        .await
        .unwrap();
    let reply: Value = serde_json::from_str(&response.text().await.unwrap()).unwrap();
    assert_eq!(reply["error"]["code"], -32700);
    let response = client.get(format!("{base}/mcp")).send().await.unwrap();
    assert_eq!(response.status().as_u16(), 405);
}

/// A v0.1.39 (`user_version` 9) ledger as production holds it: rooms with devices in
/// them, labels with schedules and assignments, saved Wi-Fi networks and settings.
/// The schema is what v0.1.39's `open_db` leaves; the values are made up.
fn v0_1_39_ledger(path: &std::path::Path) {
    let old = rusqlite::Connection::open(path).unwrap();
    old.execute_batch(&format!(
        "CREATE TABLE rooms (
            id INTEGER PRIMARY KEY,
            name TEXT NOT NULL UNIQUE
        );
        CREATE TABLE settings (
            key TEXT PRIMARY KEY,
            value TEXT NOT NULL
        );
        CREATE TABLE device_labels (
            device_id INTEGER NOT NULL REFERENCES devices(id) ON DELETE CASCADE,
            label_id INTEGER NOT NULL REFERENCES labels(id) ON DELETE CASCADE,
            PRIMARY KEY (device_id, label_id)
        );
        CREATE TABLE wifi_networks (
            id INTEGER PRIMARY KEY,
            ssid TEXT NOT NULL UNIQUE,
            password TEXT NOT NULL,
            for_devices INTEGER NOT NULL DEFAULT 0
        );
        CREATE TABLE \"devices\" (
            id INTEGER PRIMARY KEY,
            room_id INTEGER REFERENCES rooms(id) ON DELETE RESTRICT,
            qr_payload TEXT UNIQUE,
            vendor TEXT,
            serial_number TEXT,
            mac TEXT UNIQUE,
            name TEXT NOT NULL DEFAULT '',
            created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%SZ', 'now')),
            ignored INTEGER NOT NULL DEFAULT 0,
            vendor_id INTEGER,
            product_id INTEGER,
            UNIQUE (vendor, serial_number),
            CHECK (qr_payload IS NOT NULL OR serial_number IS NOT NULL)
        );
        CREATE TABLE \"labels\" (
            id INTEGER PRIMARY KEY,
            name TEXT NOT NULL UNIQUE,
            auto INTEGER NOT NULL DEFAULT 0,
            override_level INTEGER,
            override_kelvin INTEGER,
            \"on\" INTEGER
        );
        CREATE TABLE label_schedules (
            label_id INTEGER NOT NULL REFERENCES labels(id) ON DELETE CASCADE,
            minute INTEGER NOT NULL,
            \"on\" INTEGER NOT NULL,
            PRIMARY KEY (label_id, minute)
        );
        PRAGMA user_version = 9;
        INSERT INTO rooms VALUES (1, '部屋A'), (2, '部屋B'), (3, '部屋C'), (4, '部屋D');
        INSERT INTO settings VALUES ('light_schedule', '{{\"enabled\":true}}');
        INSERT INTO wifi_networks VALUES (1, 'fake-iot', 'fake-pass-1', 1), (2, 'fake-home', 'fake-pass-2', 0);
        INSERT INTO devices
            (id, room_id, qr_payload, vendor, serial_number, mac, name, created_at, ignored, vendor_id, product_id)
            VALUES
            (1, 1, NULL, 'Aqara', 't2-b', NULL, '灯A', '2026-10-01T00:00:00Z', 0, NULL, NULL),
            (2, 2, '{MANUAL}', 'Tapo', '{TAPO}', '00:11:22:33:44:55', '灯B', '2026-10-02T00:00:00Z', 1, NULL, NULL),
            (3, 3, '{QR}', NULL, NULL, NULL, '', '2026-10-03T00:00:00Z', 0, 65521, 32769),
            (4, NULL, NULL, 'Plugco', 'plug-a', NULL, '差込A', '2026-10-04T00:00:00Z', 0, NULL, NULL),
            (5, 4, NULL, 'Tapo', 'tapo-desk', NULL, '灯C', '2026-10-05T00:00:00Z', 0, NULL, NULL);
        INSERT INTO labels VALUES (1, '自動調光', 1, NULL, NULL, 1), (2, '固定A', 0, 254, 5000, NULL);
        INSERT INTO label_schedules VALUES (1, 0, 0), (1, 300, 1), (2, 1380, 1);
        INSERT INTO device_labels VALUES (1, 1), (2, 1), (4, 1), (5, 2), (1, 2);"
    ))
    .unwrap();
}

/// Every row of `table` as JSON text, in rowid order, for comparing before and after.
fn rows(db: &rusqlite::Connection, table: &str, columns: &str) -> Vec<String> {
    db.prepare(&format!(
        "SELECT json_array({columns}) FROM {table} ORDER BY rowid"
    ))
    .unwrap()
    .query_map([], |row| row.get(0))
    .unwrap()
    .collect::<rusqlite::Result<_>>()
    .unwrap()
}

const DEVICE_COLUMNS: &str =
    "id, qr_payload, vendor, serial_number, mac, name, created_at, ignored, vendor_id, product_id";

#[test]
fn opening_a_v0_1_39_ledger_drops_rooms_and_keeps_everything_else() {
    let scratch = Scratch::new("v9");
    let path = scratch.path().join("home-link.db");
    v0_1_39_ledger(&path);
    let before = {
        let old = rusqlite::Connection::open(&path).unwrap();
        [
            rows(&old, "devices", DEVICE_COLUMNS),
            rows(
                &old,
                "labels",
                "id, name, auto, override_level, override_kelvin, \"on\"",
            ),
            rows(&old, "device_labels", "device_id, label_id"),
            rows(&old, "label_schedules", "label_id, minute, \"on\""),
            rows(&old, "wifi_networks", "id, ssid, password, for_devices"),
            rows(&old, "settings", "key, value"),
        ]
    };

    // Opening twice: the second open must not bring the rooms back.
    for _ in 0..2 {
        let db = home_link::open_db(path.to_str().unwrap()).unwrap();
        let after = [
            rows(&db, "devices", DEVICE_COLUMNS),
            rows(
                &db,
                "labels",
                "id, name, auto, override_level, override_kelvin, \"on\"",
            ),
            rows(&db, "device_labels", "device_id, label_id"),
            rows(&db, "label_schedules", "label_id, minute, \"on\""),
            rows(&db, "wifi_networks", "id, ssid, password, for_devices"),
            rows(&db, "settings", "key, value"),
        ];
        assert_eq!(after, before);
        let rooms: i64 = db
            .query_row(
                "SELECT count(*) FROM sqlite_schema WHERE name = 'rooms'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(rooms, 0);
        let columns: Vec<String> = db
            .prepare("SELECT name FROM pragma_table_info('devices')")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert!(!columns.contains(&"room_id".to_owned()), "{columns:?}");
        let schema: String = db
            .query_row("SELECT group_concat(sql) FROM sqlite_schema", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert!(!schema.contains("room"), "{schema}");
        let version: i64 = db
            .pragma_query_value(None, "user_version", |r| r.get(0))
            .unwrap();
        assert_eq!(version, 15);
        let broken: i64 = db
            .query_row("SELECT count(*) FROM pragma_foreign_key_check", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(broken, 0);
    }

    // A device's labels still go with it, and new devices go in without a room.
    let db = home_link::open_db(path.to_str().unwrap()).unwrap();
    db.execute("DELETE FROM devices WHERE id = 1", []).unwrap();
    assert_eq!(
        rows(&db, "device_labels", "device_id, label_id"),
        ["[2,1]", "[4,1]", "[5,2]"]
    );
    db.execute(
        "INSERT INTO devices (vendor, serial_number, name) VALUES ('Tapo', 'new', '新')",
        [],
    )
    .unwrap();
}

#[tokio::test]
async fn rooms_are_gone_from_the_api_and_the_mcp() {
    let (addr, _, _) = fake_light_server(home_nodes(), Fake::default()).await;
    let (app, _) = light_app(addr).await;

    for (method, uri) in [
        ("GET", "/api/rooms"),
        ("POST", "/api/rooms"),
        ("PATCH", "/api/rooms/1"),
        ("DELETE", "/api/rooms/1"),
    ] {
        let (status, body) = call(&app, method, uri, Some(json!({ "name": "部屋A" }))).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{method} {uri}");
        assert_eq!(body["error"], "not_found");
    }
    let (status, device) = call(&app, "GET", "/api/devices/1", None).await;
    assert_eq!(status, StatusCode::OK);
    let (status, error) = call(
        &app,
        "PATCH",
        "/api/devices/1",
        Some(json!({ "room_id": null })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(error["error"], "invalid_device_update");
    assert!(!error["message"].as_str().unwrap().contains("部屋"));

    let mut answers = vec![device];
    for uri in [
        "/api/devices",
        "/api/lights",
        "/api/lights/schedule",
        "/api/status",
    ] {
        let (status, body) = call(&app, "GET", uri, None).await;
        assert_eq!(status, StatusCode::OK, "{uri} {body}");
        answers.push(body);
    }
    let (status, body) = call(&app, "POST", "/api/lights/off", None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    answers.push(body);
    let request = json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call",
        "params": { "name": "list_devices", "arguments": {} } });
    let response = app
        .clone()
        .oneshot(
            Request::post("/mcp")
                .header("content-type", "application/json")
                .body(Body::from(request.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    let reply: Value =
        serde_json::from_slice(&to_bytes(response.into_body(), usize::MAX).await.unwrap()).unwrap();
    let (devices, error) = tool_result(&reply);
    assert!(
        !error && devices.as_array().unwrap().len() == 3,
        "{devices}"
    );
    answers.push(devices);
    let tools = json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list" });
    let response = app
        .clone()
        .oneshot(
            Request::post("/mcp")
                .header("content-type", "application/json")
                .body(Body::from(tools.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    answers.push(
        serde_json::from_slice(&to_bytes(response.into_body(), usize::MAX).await.unwrap()).unwrap(),
    );
    for answer in answers {
        let text = answer.to_string();
        assert!(!text.contains("room") && !text.contains("部屋"), "{text}");
    }
}

/// A Room Air Conditioner on Wi-Fi as the home-server child serves it, beside a bulb and a plug:
/// cooling at 26℃, off, its fan read as Off, sending in the first of two IR protocols.
fn aircon_nodes() -> Value {
    let mut nodes = plug_nodes();
    nodes.as_array_mut().unwrap().push(json!(
        { "node_id": 40, "available": true, "attributes": {
            "0/40/1": "Airco", "0/40/15": "ac-1", "0/40/3": "Room Air Conditioner",
            "0/29/0": [{ "0": 22, "1": 1 }],
            "1/29/0": [{ "0": 114, "1": 1 }], "1/6/0": false,
            "1/513/28": 3, "1/513/17": 2600, "1/513/18": 2000, "1/514/0": 0,
            "1/80/2": [
                { "0": "HITACHI_AC424", "1": 0, "2": [] },
                { "0": "HITACHI_AC344", "1": 1, "2": [] },
            ],
            "1/80/3": 0,
        }}
    ));
    nodes
}

/// What the air conditioner received: each write as `path=value`, and On or Off.
fn aircon_writes(commands: &Arc<Mutex<Vec<Value>>>) -> Vec<String> {
    aircon_writes_to(commands, 40)
}

/// What the air conditioner on `node` received, as [`aircon_writes`] tells it.
fn aircon_writes_to(commands: &Arc<Mutex<Vec<Value>>>, node: u64) -> Vec<String> {
    commands
        .lock()
        .unwrap()
        .iter()
        .filter_map(|c| {
            if c["write"] == node {
                Some(format!("{}={}", c["path"].as_str().unwrap(), c["value"]))
            } else if c["node_id"] == node {
                Some(c["command_name"].as_str().unwrap().to_owned())
            } else {
                None
            }
        })
        .collect()
}

fn cool(celsius: i64, from_cooling: i64) -> Vec<String> {
    let (cooling, heating) = (
        format!("1/513/17={}", celsius * 100),
        format!("1/513/18={}", (celsius - 2) * 100),
    );
    let setpoints = if celsius * 100 < from_cooling {
        [heating, cooling]
    } else {
        [cooling, heating]
    };
    [
        setpoints.to_vec(),
        vec!["1/513/28=3".into(), "1/514/0=5".into(), "On".into()],
    ]
    .concat()
}

const HOT: home_link::meter::Reading = home_link::meter::Reading {
    temperature: 28.0,
    humidity: 50,
    co2: 600,
    battery: 90,
};

static AIRCON_CLOCK: std::sync::atomic::AtomicI64 = std::sync::atomic::AtomicI64::new(NIGHT);

fn aircon_clock() -> i64 {
    AIRCON_CLOCK.load(Ordering::Relaxed)
}

fn aircon_home(addr: SocketAddr, path: &std::path::Path) -> (home_link::Home, Router) {
    let db = home_link::open_db(path.to_str().unwrap()).unwrap();
    let home = home_link::Home::new(db, Some(format!("ws://{addr}/ws")))
        .with_clock(aircon_clock)
        .with_config(aircon_config());
    let app = home.router();
    (home, app)
}

#[tokio::test]
#[allow(clippy::too_many_lines, reason = "one scenario, step after step")]
async fn the_sensor_drives_the_aircon_under_its_label_unless_switched_off() {
    let mut nodes = aircon_nodes();
    nodes.as_array_mut().unwrap().extend([
        climate_sensor(88, "w100-1", true),
        climate_sensor(89, "w100-2", false),
        climate_sensor(90, "w100-3", true),
    ]);
    let fake = Fake::default();
    let edits = fake.edits.clone();
    let room = |tenths: i64| {
        edits
            .lock()
            .unwrap()
            .push((88, "1/1026/0", json!(tenths * 10)));
    };
    let (addr, commands, _) = fake_light_server(nodes, fake).await;
    let scratch = Scratch::new("sensor");
    let path = scratch.path().join("home-link.db");
    let (home, app) = aircon_home(addr, &path);
    let sql = home_link::open_db(path.to_str().unwrap()).unwrap();
    let aircon = add_device(
        &app,
        &sql,
        json!({ "vendor": "Airco", "serial_number": "ac-1", "name": "エアコン" }),
    )
    .await;
    let bedroom = add_device(
        &app,
        &sql,
        json!({ "vendor": "Aqara", "serial_number": "w100-1", "name": "寝室・温湿度計" }),
    )
    .await;
    let silent = add_device(
        &app,
        &sql,
        json!({ "vendor": "Aqara", "serial_number": "w100-2", "name": "寝室・予備" }),
    )
    .await;
    // At 28.33℃ too, but under no label of the air conditioner's.
    let elsewhere = add_device(
        &app,
        &sql,
        json!({ "vendor": "Aqara", "serial_number": "w100-3", "name": "物置き・温湿度計" }),
    )
    .await;
    assert_eq!(
        (&bedroom["kind"], &bedroom["on"], &bedroom["climate"]),
        (
            &json!("sensor"),
            &json!(true),
            &json!({ "temperature": 28.33, "humidity": 51.96, "battery": 100 })
        )
    );
    assert_eq!(silent["state"], "no_response");
    assert_eq!(
        (&aircon["kind"], &aircon["climate"]),
        (&json!("aircon"), &Value::Null)
    );

    // No sensor shares a label with the air conditioner yet.
    home.adjust_aircon(NIGHT).await;
    assert_eq!(aircon_writes(&commands), Vec::<String>::new());
    let (_, view) = call(&app, "GET", "/api/aircon", None).await;
    assert_eq!(
        (
            &view["aircons"][0]["sensor"],
            &view["aircons"][0]["reading"],
            &view["runs"][0]["result"]
        ),
        (&Value::Null, &Value::Null, &json!("no_reading"))
    );

    let label = create_label(&app, json!({ "name": "bedroom" })).await;
    for device in [&aircon, &bedroom, &silent] {
        assert_eq!(assign(&app, device, &[&label]).await.0, StatusCode::OK);
    }
    // Above 25℃: cooling at 25℃, once.
    home.adjust_aircon(NIGHT).await;
    assert_eq!(aircon_writes(&commands), cool(25, 2600));
    commands.lock().unwrap().clear();
    home.adjust_aircon(NIGHT + 600).await;
    assert_eq!(aircon_writes(&commands), Vec::<String>::new());
    let (_, view) = call(&app, "GET", "/api/aircon", None).await;
    assert_eq!(
        (
            &view["aircons"][0]["sensor"],
            &view["aircons"][0]["reading"]
        ),
        (
            &json!({ "id": bedroom["id"], "name": "寝室・温湿度計" }),
            &json!({ "temperature": 28.33, "humidity": 51.96 })
        )
    );
    assert_eq!(
        view["aircons"][0]["reason"],
        "室温が28.3℃で25℃を超えているが、冷房25℃で運転中"
    );
    assert!(view.get("target").is_none(), "{view}");

    // 22–25℃ leaves it; below 22℃ stops the cooling, once.
    for (tenths, writes) in [(220, vec![]), (219, vec!["Off".to_owned()]), (219, vec![])] {
        room(tenths);
        home.adjust_aircon(NIGHT + 1200).await;
        assert_eq!(aircon_writes(&commands), writes, "{tenths}");
        commands.lock().unwrap().clear();
    }
    // Below 15℃: heating at 20℃, kept heating below 22℃ and stopped from it, once; above 25℃ cooling again.
    room(149);
    home.adjust_aircon(NIGHT + 1800).await;
    assert_eq!(
        aircon_writes(&commands),
        [
            "1/513/18=2000",
            "1/513/17=2200",
            "1/513/28=4",
            "1/514/0=5",
            "On"
        ]
    );
    commands.lock().unwrap().clear();
    for (tenths, writes) in [(219, vec![]), (220, vec!["Off".to_owned()]), (220, vec![])] {
        room(tenths);
        home.adjust_aircon(NIGHT + 2400).await;
        assert_eq!(aircon_writes(&commands), writes, "{tenths}");
        commands.lock().unwrap().clear();
    }
    room(251);
    home.adjust_aircon(NIGHT + 3000).await;
    assert_eq!(aircon_writes(&commands), cool(25, 2200));
    commands.lock().unwrap().clear();

    // A sensor switched off drives nothing; the other under the label does not answer.
    room(149);
    let uri = format!("/api/devices/{}/off", bedroom["id"]);
    let (status, body) = call(&app, "POST", &uri, None).await;
    assert_eq!(
        (status, &body["state"]),
        (StatusCode::OK, &json!("off")),
        "{body}"
    );
    let (_, listed) = call(
        &app,
        "GET",
        &format!("/api/devices/{}", bedroom["id"]),
        None,
    )
    .await;
    assert_eq!(listed["on"], false);
    home.adjust_aircon(NIGHT + 3600).await;
    assert_eq!(aircon_writes(&commands), Vec::<String>::new());
    let (_, view) = call(&app, "GET", "/api/aircon", None).await;
    assert_eq!(view["runs"][0]["result"], "no_reading");
    // Switched on, it drives at once.
    let uri = format!("/api/devices/{}/on", bedroom["id"]);
    let (status, _) = call(&app, "POST", &uri, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        aircon_writes(&commands),
        [
            "1/513/18=2000",
            "1/513/17=2200",
            "1/513/28=4",
            "1/514/0=5",
            "On"
        ]
    );
    commands.lock().unwrap().clear();

    let _ = elsewhere;
}

#[tokio::test]
#[allow(clippy::too_many_lines, reason = "one scenario, step after step")]
async fn each_aircon_follows_the_sensor_under_its_own_label() {
    let mut nodes = aircon_nodes();
    nodes.as_array_mut().unwrap().extend([
        json!({ "node_id": 41, "available": true, "attributes": {
            "0/40/1": "Airco", "0/40/15": "ac-2", "0/40/3": "Room Air Conditioner",
            "0/29/0": [{ "0": 22, "1": 1 }],
            "1/29/0": [{ "0": 114, "1": 1 }], "1/6/0": false,
            "1/513/28": 3, "1/513/17": 2600, "1/513/18": 2000, "1/514/0": 0,
        }}),
        climate_sensor(88, "w100-1", true),
    ]);
    let fake = Fake::default();
    // The bedroom at 22℃: nothing to send there.
    fake.edits
        .lock()
        .unwrap()
        .push((88, "1/1026/0", json!(2200)));
    let (addr, commands, _) = fake_light_server(nodes, fake).await;
    let scratch = Scratch::new("two-ac");
    let path = scratch.path().join("home-link.db");
    let (home, app) = aircon_home(addr, &path);
    home.record_meter(HOT, aircon_clock());
    let sql = home_link::open_db(path.to_str().unwrap()).unwrap();
    let bedroom_ac = add_device(
        &app,
        &sql,
        json!({ "vendor": "Airco", "serial_number": "ac-1", "name": "寝室のエアコン" }),
    )
    .await;
    let living_ac = add_device(
        &app,
        &sql,
        json!({ "vendor": "Airco", "serial_number": "ac-2", "name": "リビングのエアコン" }),
    )
    .await;
    let sensor = add_device(
        &app,
        &sql,
        json!({ "vendor": "Aqara", "serial_number": "w100-1", "name": "寝室・温湿度計" }),
    )
    .await;
    let bedroom = create_label(&app, json!({ "name": "bedroom" })).await;
    let living = create_label(&app, json!({ "name": "living" })).await;
    for device in [&bedroom_ac, &sensor] {
        assert_eq!(assign(&app, device, &[&bedroom]).await.0, StatusCode::OK);
    }
    assert_eq!(assign(&app, &living_ac, &[&living]).await.0, StatusCode::OK);
    let (status, _) = call(
        &app,
        "PUT",
        "/api/meter",
        Some(json!({ "name": "リビング" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    // The meter is under no label yet: the living room's air conditioner has no sensor.
    home.adjust_aircon(NIGHT).await;
    assert_eq!(aircon_writes_to(&commands, 41), Vec::<String>::new());
    let (_, view) = call(&app, "GET", "/api/aircon", None).await;
    let aircons = view["aircons"].as_array().unwrap();
    assert_eq!(aircons.len(), 2, "{view}");
    assert_eq!(
        (
            &aircons[0]["name"],
            &aircons[0]["sensor"],
            &aircons[0]["reason"]
        ),
        (
            &json!("寝室のエアコン"),
            &json!({ "id": sensor["id"], "name": "寝室・温湿度計" }),
            &json!("室温が22.0℃で22〜25℃のため、変えない")
        )
    );
    assert_eq!(
        (
            &aircons[1]["name"],
            &aircons[1]["sensor"],
            &aircons[1]["reason"]
        ),
        (
            &json!("リビングのエアコン"),
            &Value::Null,
            &json!("同じラベルに入のセンサーが無いか、室温を読めないため、送らない")
        )
    );
    let runs = view["runs"].as_array().unwrap();
    assert_eq!(
        (&runs[0]["aircon"], &runs[1]["aircon"]),
        (&json!("リビングのエアコン"), &json!("寝室のエアコン"))
    );

    // Under the living room's label, the meter drives its air conditioner at once, and no other.
    let (status, view) = call(
        &app,
        "PUT",
        "/api/meter",
        Some(json!({ "labels": [living["id"]] })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{view}");
    assert_eq!(
        (&view["name"], &view["labels"], &view["on"]),
        (
            &json!("リビング"),
            &json!([{ "id": living["id"], "name": "living" }]),
            &json!(true)
        )
    );
    assert_eq!(aircon_writes_to(&commands, 41), cool(25, 2600));
    assert_eq!(aircon_writes(&commands), Vec::<String>::new());
    let (_, view) = call(&app, "GET", "/api/aircon", None).await;
    assert_eq!(
        (
            &view["aircons"][1]["sensor"],
            &view["aircons"][1]["reading"]
        ),
        (
            &json!({ "id": null, "name": "リビング" }),
            &json!({ "temperature": 28.0, "humidity": 50.0 })
        )
    );
    commands.lock().unwrap().clear();

    // Switched off, the meter drives nothing; a stale reading neither.
    let (status, view) = call(&app, "PUT", "/api/meter", Some(json!({ "on": false }))).await;
    assert_eq!((status, &view["on"]), (StatusCode::OK, &json!(false)));
    home.adjust_aircon(NIGHT + 600).await;
    let (_, view) = call(&app, "GET", "/api/aircon", None).await;
    assert_eq!(view["aircons"][1]["sensor"], Value::Null);
    assert_eq!(
        call(&app, "PUT", "/api/meter", Some(json!({ "on": true })))
            .await
            .0,
        StatusCode::OK
    );
    commands.lock().unwrap().clear();
    home.record_meter(HOT, aircon_clock() - 3600);
    home.adjust_aircon(NIGHT + 1200).await;
    let (_, view) = call(&app, "GET", "/api/aircon", None).await;
    assert_eq!(view["aircons"][1]["sensor"], Value::Null);
    assert_eq!(sent(&commands), Vec::<Value>::new());

    // Under one more label, 空調, both are switched together: off stops both, on starts both.
    let together = create_label(&app, json!({ "name": "空調" })).await;
    for (device, room) in [(&bedroom_ac, &bedroom), (&living_ac, &living)] {
        assert_eq!(
            assign(&app, device, &[room, &together]).await.0,
            StatusCode::OK
        );
    }
    for (op, command) in [("off", "Off"), ("on", "On")] {
        let (status, body) = label_op(&app, &together, op).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(
            (aircon_writes(&commands), aircon_writes_to(&commands, 41)),
            (vec![command.to_owned()], vec![command.to_owned()]),
            "{op}"
        );
        commands.lock().unwrap().clear();
    }

    for bad in [
        json!({}),
        json!({ "labels": "living" }),
        json!({ "on": "yes" }),
        json!({ "colour": 1 }),
    ] {
        let (status, body) = call(&app, "PUT", "/api/meter", Some(bad.clone())).await;
        assert_eq!(
            (status, &body["error"]),
            (StatusCode::BAD_REQUEST, &json!("invalid_meter")),
            "{bad}"
        );
    }
    let (status, body) = call(&app, "PUT", "/api/meter", Some(json!({ "labels": [999] }))).await;
    assert_eq!(
        (status, &body["error"]),
        (StatusCode::NOT_FOUND, &json!("label_not_found"))
    );
}

/// Everything logged on this thread, as the container's log shows it.
#[derive(Clone, Default)]
struct Captured(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for Captured {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl Captured {
    fn lines(&self, name: &str) -> Vec<String> {
        String::from_utf8(self.0.lock().unwrap().clone())
            .unwrap()
            .lines()
            .filter(|line| line.contains(name))
            .map(str::to_owned)
            .collect()
    }
}

#[tokio::test]
#[allow(clippy::too_many_lines, reason = "one scenario, step after step")]
async fn each_aircon_run_is_logged_on_one_line_without_the_address() {
    let captured = Captured::default();
    let writer = captured.clone();
    log_everywhere();
    let _logging = tracing::subscriber::set_default(
        tracing_subscriber::fmt()
            .with_ansi(false)
            .with_writer(move || writer.clone())
            .finish(),
    );
    // GSI finds the address; Open-Meteo fails, so the room alone decides.
    let outside = Router::new()
        .route("/gsi", axum::routing::get(|| async { NAHA }))
        .route(
            "/meteo",
            axum::routing::get(|| async { StatusCode::SERVICE_UNAVAILABLE }),
        );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let outside_addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, outside).await.unwrap() });
    let mut nodes = aircon_nodes();
    nodes
        .as_array_mut()
        .unwrap()
        .push(climate_sensor(88, "w100-1", true));
    let (addr, _, _) = fake_light_server(nodes, Fake::default()).await;
    let (db, sql) = ledger();
    let home = home_link::Home::new(db, Some(format!("ws://{addr}/ws")))
        .with_clock(|| NIGHT)
        .with_config(aircon_config())
        .with_outside(home_link::Outside {
            gsi_url: format!("http://{outside_addr}/gsi"),
            open_meteo_url: format!("http://{outside_addr}/meteo"),
        });
    let app = home.router();
    let aircon = add_device(
        &app,
        &sql,
        json!({ "vendor": "Airco", "serial_number": "ac-1", "name": "エアコン" }),
    )
    .await;
    let sensor = add_device(
        &app,
        &sql,
        json!({ "vendor": "Aqara", "serial_number": "w100-1", "name": "寝室・温湿度計" }),
    )
    .await;
    let (status, _) = call(
        &app,
        "PUT",
        "/api/location",
        Some(json!({ "address": "沖縄県那覇市泉崎1-1-1" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    // No sensor under its label, sent, then unchanged.
    home.adjust_aircon(NIGHT).await;
    let label = create_label(&app, json!({ "name": "bedroom" })).await;
    for device in [&aircon, &sensor] {
        assert_eq!(assign(&app, device, &[&label]).await.0, StatusCode::OK);
    }
    home.adjust_aircon(NIGHT).await;
    home.adjust_aircon(NIGHT + 600).await;
    // Failed: no matterjs-server to send to.
    let unset = home_link::Home::new(home_link::open_db(":memory:").unwrap(), None);
    unset.adjust_aircon(NIGHT).await;

    let lines: Vec<_> = captured
        .lines("aircon adjusted")
        .into_iter()
        .filter(|line| line.contains("trigger=\"scheduled\""))
        .collect();
    assert_eq!(lines.len(), 4, "{lines:#?}");
    for (line, result) in lines
        .iter()
        .zip(["no_reading", "sent", "unchanged", "failed"])
    {
        assert!(line.contains(" INFO "), "{line}");
        assert!(line.contains(&format!("result=\"{result}\"")), "{line}");
        assert!(line.contains("reason=\""), "{line}");
    }
    assert!(
        lines[0].contains("command=null sensor=null temperature=null"),
        "{}",
        lines[0]
    );
    assert!(
        lines[1].contains(r#"command={"celsius":25,"mode":"cool","power":"on"} sensor="寝室・温湿度計" temperature=28.33 humidity=51.96 outdoor=null"#),
        "{}",
        lines[1]
    );
    assert!(
        lines[1].contains("reason=\"室温が28.3℃で25℃を超えたため、冷房25℃にする\""),
        "{}",
        lines[1]
    );
    // A sent run is that one line; a failed one keeps its warning beside it.
    assert_eq!(captured.lines("aircon sent"), Vec::<String>::new());
    assert_eq!(captured.lines("aircon adjustment failed").len(), 1);
    for place in ["泉崎", "那覇", "26.21", "127.68"] {
        assert_eq!(captured.lines(place), Vec::<String>::new(), "{place}");
    }
}

#[tokio::test]
async fn an_aircon_switches_alone_and_under_its_labels_as_a_plug_does() {
    let (addr, commands, _) = fake_light_server(aircon_nodes(), Fake::default()).await;
    let (db, sql) = ledger();
    let home = home_link::Home::new(db, Some(format!("ws://{addr}/ws")))
        .with_clock(|| NIGHT)
        .with_config(lights_config());
    let app = home.router();
    let aircon = add_device(
        &app,
        &sql,
        json!({ "vendor": "Airco", "serial_number": "ac-1" }),
    )
    .await;
    let plug = add_device(
        &app,
        &sql,
        json!({ "vendor": "Plugco", "serial_number": "plug-a" }),
    )
    .await;
    add_device(
        &app,
        &sql,
        json!({ "vendor": "Tapo", "serial_number": TAPO }),
    )
    .await;
    let label = create_label(&app, json!({ "name": "居間" })).await;
    assert_eq!(assign(&app, &aircon, &[&label]).await.0, StatusCode::OK);
    assert_eq!(assign(&app, &plug, &[&label]).await.0, StatusCode::OK);

    assert_eq!(
        (&aircon["kind"], &aircon["on"]),
        (&json!("aircon"), &json!(false))
    );

    // Its own switch reaches it.
    for op in ["on", "off"] {
        let uri = format!("/api/devices/{}/{op}", aircon["id"]);
        let (status, body) = call(&app, "POST", &uri, None).await;
        assert_eq!(
            (status, &body["state"]),
            (StatusCode::OK, &json!(op)),
            "{body}"
        );
    }
    assert_eq!(aircon_writes(&commands), ["On", "Off"]);
    commands.lock().unwrap().clear();

    // Its label's switch reaches it with the plug; the lights' switch and adjustment do not.
    for op in ["on", "off"] {
        let (status, body) = label_op(&app, &label, op).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let (status, body) = call(&app, "POST", &format!("/api/lights/{op}"), None).await;
        assert_eq!(status, StatusCode::OK, "{body}");
    }
    home.adjust(NIGHT, "scheduled").await;
    assert_eq!(aircon_writes(&commands), ["On", "Off"]);
    let touched: Vec<_> = sent(&commands)
        .iter()
        .map(|c| {
            c["node_id"]
                .as_u64()
                .or(c["args"]["node_id"].as_u64())
                .unwrap()
        })
        .collect();
    assert!(touched.contains(&20) && touched.contains(&5), "{touched:?}");
    commands.lock().unwrap().clear();

    // No switch of the air conditioners' own is left: labels switch them.
    for (method, uri, status) in [
        ("PUT", "/api/aircon", StatusCode::METHOD_NOT_ALLOWED),
        ("POST", "/api/aircon/toggle", StatusCode::NOT_FOUND),
    ] {
        let body = Some(json!({ "on": false }));
        assert_eq!(call(&app, method, uri, body).await.0, status, "{uri}");
    }
    let (_, view) = call(&app, "GET", "/api/aircon", None).await;
    assert!(view.get("on").is_none(), "{view}");

    // An ignored air conditioner is not driven.
    let (status, _) = call(
        &app,
        "PATCH",
        &format!("/api/devices/{}", aircon["id"]),
        Some(json!({ "ignored": true })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    home.adjust_aircon(NIGHT).await;
    assert!(aircon_writes(&commands).is_empty());
    let (_, view) = call(&app, "GET", "/api/aircon", None).await;
    assert_eq!(
        (&view["aircons"], &view["runs"][0]["result"]),
        (&json!([]), &json!("no_aircon"))
    );
}

#[tokio::test]
async fn a_device_changes_to_one_of_its_modes() {
    let (addr, commands, _) = fake_light_server(aircon_nodes(), Fake::default()).await;
    let (db, sql) = ledger();
    let app = home_link::Home::new(db, Some(format!("ws://{addr}/ws"))).router();
    let aircon = add_device(
        &app,
        &sql,
        json!({ "vendor": "Airco", "serial_number": "ac-1" }),
    )
    .await;
    let plug = add_device(
        &app,
        &sql,
        json!({ "vendor": "Plugco", "serial_number": "plug-a" }),
    )
    .await;
    assert_eq!(
        aircon["modes"],
        json!({ "current": 0, "options": [
            { "mode": 0, "label": "HITACHI_AC424" },
            { "mode": 1, "label": "HITACHI_AC344" },
        ]})
    );
    assert!(plug["modes"].is_null(), "{plug}");

    let uri = format!("/api/devices/{}/mode", aircon["id"]);
    let (status, body) = call(&app, "POST", &uri, Some(json!({ "mode": 1 }))).await;
    assert_eq!(
        (status, &body["mode"]),
        (StatusCode::OK, &json!(1)),
        "{body}"
    );
    let changes: Vec<_> = sent(&commands)
        .iter()
        .filter(|c| c["node_id"] == 40)
        .map(|c| {
            (
                c["endpoint_id"].clone(),
                c["command_name"].clone(),
                c["payload"].clone(),
            )
        })
        .collect();
    assert_eq!(
        changes,
        [(json!(1), json!("ChangeToMode"), json!({ "newMode": 1 }))]
    );
    let (_, device) = call(&app, "GET", &format!("/api/devices/{}", aircon["id"]), None).await;
    assert_eq!(device["modes"]["current"], 1);
    commands.lock().unwrap().clear();

    // A mode it does not offer, and a device without modes, are refused unsent.
    let (status, body) = call(&app, "POST", &uri, Some(json!({ "mode": 7 }))).await;
    assert_eq!(
        (status, &body["error"]),
        (StatusCode::UNPROCESSABLE_ENTITY, &json!("unknown_mode")),
        "{body}"
    );
    let uri = format!("/api/devices/{}/mode", plug["id"]);
    let (status, body) = call(&app, "POST", &uri, Some(json!({ "mode": 0 }))).await;
    assert_eq!(
        (status, &body["error"]),
        (StatusCode::CONFLICT, &json!("no_modes")),
        "{body}"
    );
    assert!(sent(&commands).is_empty());
}

/// What the stand-in for GSI and Open-Meteo was asked: path, query and User-Agent.
type Asked = Arc<Mutex<Vec<(String, String, String)>>>;

/// The temperature outside the stand-in answers with, in tenths of a degree, and how many
/// seconds before the clock its time is; a failing Open-Meteo below -1000.
static OUTSIDE_TENTHS: std::sync::atomic::AtomicI64 = std::sync::atomic::AtomicI64::new(300);
static OUTSIDE_AGE: std::sync::atomic::AtomicI64 = std::sync::atomic::AtomicI64::new(0);
static OUTSIDE_CLOCK: std::sync::atomic::AtomicI64 = std::sync::atomic::AtomicI64::new(NIGHT);

fn outside_clock() -> i64 {
    OUTSIDE_CLOCK.load(Ordering::Relaxed)
}

/// GSI's answer for 沖縄県那覇市泉崎1-1-1, as GSI shapes it.
const NAHA: &str = r#"[{"geometry":{"coordinates":[127.681229,26.212312],"type":"Point"},"type":"Feature","properties":{"addressCode":"","title":"沖縄県那覇市泉崎一丁目"}}]"#;

/// GSI's address search and Open-Meteo on loopback: 那覇 for an address with 那覇, nothing
/// for one with 見つからない, a server error for one with 落ちる.
async fn fake_outside() -> (home_link::Outside, Asked) {
    let asked = Asked::default();
    let log = asked.clone();
    let record = move |uri: &axum::http::Uri, headers: &axum::http::HeaderMap| {
        let agent = headers["user-agent"]
            .to_str()
            .unwrap_or_default()
            .to_owned();
        log.lock().unwrap().push((
            uri.path().to_owned(),
            uri.query().unwrap_or_default().to_owned(),
            agent,
        ));
    };
    let gsi_record = record.clone();
    let app = Router::new()
        .route(
            "/gsi",
            axum::routing::get(
                move |uri: axum::http::Uri, headers: axum::http::HeaderMap| async move {
                    gsi_record(&uri, &headers);
                    let query = uri.query().unwrap_or_default().to_owned();
                    let query = percent_decode(&query);
                    if query.contains("落ちる") {
                        (StatusCode::INTERNAL_SERVER_ERROR, String::new())
                    } else if query.contains("那覇") {
                        (StatusCode::OK, NAHA.to_owned())
                    } else {
                        (StatusCode::OK, "[]".to_owned())
                    }
                },
            ),
        )
        .route(
            "/meteo",
            axum::routing::get(
                move |uri: axum::http::Uri, headers: axum::http::HeaderMap| async move {
                    record(&uri, &headers);
                    let tenths = OUTSIDE_TENTHS.load(Ordering::Relaxed);
                    if tenths < -1000 {
                        return (StatusCode::INTERNAL_SERVER_ERROR, String::new());
                    }
                    // The quarter hour the clock is in, `age` seconds before, in GMT.
                    let at = outside_clock() - OUTSIDE_AGE.load(Ordering::Relaxed);
                    let at = at - at.rem_euclid(900);
                    let local = home_link::schedule::timestamp(at - 9 * 3600);
                    #[allow(clippy::cast_precision_loss, reason = "tenths of a degree, far below 2^52")]
                    let celsius = tenths as f64 / 10.0;
                    (
                        StatusCode::OK,
                        json!({ "utc_offset_seconds": 0, "timezone": "GMT",
                                "current": { "time": &local[..16], "interval": 900, "temperature_2m": celsius } })
                        .to_string(),
                    )
                },
            ),
        );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (
        home_link::Outside {
            gsi_url: format!("http://{addr}/gsi"),
            open_meteo_url: format!("http://{addr}/meteo"),
        },
        asked,
    )
}

/// `%XX` escapes and `+` decoded, enough for the address in a query.
fn percent_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'%' if i + 2 < bytes.len() => {
                out.push(u8::from_str_radix(&text[i + 1..i + 3], 16).unwrap());
                i += 3;
            }
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            byte => {
                out.push(byte);
                i += 1;
            }
        }
    }
    String::from_utf8(out).unwrap()
}

#[tokio::test]
#[allow(clippy::too_many_lines, reason = "one scenario, step after step")]
async fn the_aircon_runs_record_the_outside_of_the_registered_address() {
    let mut nodes = aircon_nodes();
    nodes
        .as_array_mut()
        .unwrap()
        .push(climate_sensor(88, "w100-1", true));
    let fake = Fake::default();
    let edits = fake.edits.clone();
    let (addr, commands, _) = fake_light_server(nodes, fake).await;
    let (outside, asked) = fake_outside().await;
    let scratch = Scratch::new("outside");
    let path = scratch.path().join("home-link.db");
    let home = home_link::Home::new(
        home_link::open_db(path.to_str().unwrap()).unwrap(),
        Some(format!("ws://{addr}/ws")),
    )
    .with_clock(outside_clock)
    .with_config(aircon_config())
    .with_outside(outside);
    let app = home.router();
    let sql = home_link::open_db(path.to_str().unwrap()).unwrap();
    let label = create_label(&app, json!({ "name": "bedroom" })).await;
    for (vendor, serial, name) in [
        ("Airco", "ac-1", "エアコン"),
        ("Aqara", "w100-1", "寝室・温湿度計"),
    ] {
        let device = add_device(
            &app,
            &sql,
            json!({ "vendor": vendor, "serial_number": serial, "name": name }),
        )
        .await;
        assert_eq!(assign(&app, &device, &[&label]).await.0, StatusCode::OK);
    }

    // Unregistered: Shinjuku.
    let (status, location) = call(&app, "GET", "/api/location", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        location,
        json!({ "address": null, "name": null, "latitude": 35.6895, "longitude": 139.6917, "pin": null, "registered": false })
    );

    // Not found, unreachable or blank: the last place stays.
    for (address, status, error) in [
        (
            "見つからない町1-1",
            StatusCode::NOT_FOUND,
            "address_not_found",
        ),
        (
            "落ちる町1-1",
            StatusCode::BAD_GATEWAY,
            "address_search_unreachable",
        ),
        ("  ", StatusCode::BAD_REQUEST, "invalid_location"),
    ] {
        let (got, body) = call(
            &app,
            "PUT",
            "/api/location",
            Some(json!({ "address": address })),
        )
        .await;
        assert_eq!(
            (got, body["error"].as_str()),
            (status, Some(error)),
            "{address}: {body}"
        );
    }
    let (_, unchanged) = call(&app, "GET", "/api/location", None).await;
    assert_eq!(unchanged, location);

    let (status, location) = call(
        &app,
        "PUT",
        "/api/location",
        Some(json!({ "address": "沖縄県那覇市泉崎1-1-1" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{location}");
    assert_eq!(
        location,
        json!({ "address": "沖縄県那覇市泉崎1-1-1", "name": "沖縄県那覇市泉崎一丁目",
                "latitude": 26.212_312, "longitude": 127.681_229, "pin": null, "registered": true })
    );
    // The home pinned by a phone outlives an address registered again.
    let pin = json!({ "latitude": 26.2125, "longitude": 127.6811 });
    let pinned = call(&app, "PUT", "/api/location", Some(json!({ "pin": pin }))).await;
    assert_eq!(pinned.0, StatusCode::OK);
    let (_, again) = call(
        &app,
        "PUT",
        "/api/location",
        Some(json!({ "address": "沖縄県那覇市泉崎1-1-1" })),
    )
    .await;
    assert_eq!(
        (&again["pin"], &again["latitude"]),
        (&pin, &json!(26.212_312)),
        "{again}"
    );
    let cleared = call(&app, "PUT", "/api/location", Some(json!({ "pin": null }))).await;
    assert_eq!(cleared.1["pin"], Value::Null);

    // Each run asks for the outside at the registered place with Chrome's User-Agent and
    // records it; the sensor alone decides.
    OUTSIDE_TENTHS.store(150, Ordering::Relaxed);
    home.adjust_aircon(NIGHT).await;
    assert_eq!(aircon_writes(&commands), cool(25, 2600));
    commands.lock().unwrap().clear();
    let meteo: Vec<_> = asked
        .lock()
        .unwrap()
        .iter()
        .filter(|(path, ..)| path == "/meteo")
        .cloned()
        .collect();
    let (_, query, agent) = &meteo[0];
    assert!(
        query.contains("latitude=26.212312") && query.contains("longitude=127.681229"),
        "{query}"
    );
    assert!(query.contains("current=temperature_2m"), "{query}");
    assert!(
        agent.contains("Windows NT 10.0") && agent.contains("Chrome/157.0.0.0"),
        "{agent}"
    );
    let gsi = asked
        .lock()
        .unwrap()
        .iter()
        .find(|(path, ..)| path == "/gsi")
        .cloned()
        .unwrap();
    assert!(gsi.2.contains("Chrome/"), "{gsi:?}");

    edits.lock().unwrap().push((88, "1/1026/0", json!(2450)));
    OUTSIDE_CLOCK.store(NIGHT + 1800, Ordering::Relaxed);
    home.adjust_aircon(NIGHT + 1800).await;
    assert_eq!(sent(&commands), Vec::<Value>::new());
    let (_, view) = call(&app, "GET", "/api/aircon", None).await;
    assert_eq!(view["outdoor"]["temperature"], 15.0, "{view}");
    assert_eq!(view["outdoor"]["fresh"], true);
    assert_eq!(view["outdoor"]["at"], "2026-10-05T23:30:00+09:00");
    assert_eq!(
        view["location"],
        json!({ "name": "沖縄県那覇市泉崎一丁目", "latitude": 26.212_312, "longitude": 127.681_229, "registered": true })
    );
    assert_eq!(
        view["aircons"][0]["reason"],
        "室温が24.5℃で22〜25℃のため、変えない"
    );

    // Two weeks of runs, oldest first, with what each saw and why.
    let (status, body) = call(&app, "GET", "/api/aircon/runs", None).await;
    assert_eq!(status, StatusCode::OK);
    let runs = body["runs"].as_array().unwrap();
    assert_eq!(runs.len(), 2, "{body}");
    assert_eq!(
        (
            &runs[0]["sensor"],
            &runs[0]["temperature"],
            &runs[0]["humidity"],
            &runs[0]["outdoor"],
            &runs[0]["result"]
        ),
        (
            &json!("寝室・温湿度計"),
            &json!(28.33),
            &json!(51.96),
            &json!(15.0),
            &json!("sent")
        )
    );
    assert_eq!(
        runs[0]["command"],
        json!({ "power": "on", "mode": "cool", "celsius": 25 })
    );
    assert_eq!(
        (&runs[1]["temperature"], &runs[1]["result"]),
        (&json!(24.5), &json!("unchanged"))
    );
    let (_, later) = call(
        &app,
        "GET",
        &format!("/api/aircon/runs?since={}", NIGHT + 1),
        None,
    )
    .await;
    assert_eq!(later["runs"].as_array().unwrap().len(), 1);
    OUTSIDE_TENTHS.store(300, Ordering::Relaxed);

    // The lights' sunrise and sunset come from the registered place.
    home.adjust(NIGHT, "scheduled").await;
    let (_, schedule) = call(&app, "GET", "/api/lights/schedule", None).await;
    let (day, _) = home_link::schedule::local(NIGHT);
    let (rise, set) = home_link::schedule::sun_times(day, 26.212_312, 127.681_229);
    assert_eq!(
        (
            &schedule["runs"][0]["sunrise"],
            &schedule["runs"][0]["sunset"]
        ),
        (
            &json!(home_link::schedule::clock(rise)),
            &json!(home_link::schedule::clock(set))
        )
    );
    assert_ne!(
        home_link::schedule::sun_times(day, 35.6895, 139.6917),
        (rise, set)
    );
}

#[test]
fn moves_changed_schedule_coordinates_to_the_home_location() {
    let scratch = Scratch::new("location");
    let path = scratch.path().join("home-link.db");
    for (place, moved) in [
        ((34.69, 135.5), Some((34.69, 135.5))),
        ((35.6895, 139.6917), None),
    ] {
        {
            // A 0.1.47 database: user_version 10, coordinates in the light schedule.
            let db = home_link::open_db(path.to_str().unwrap()).unwrap();
            db.execute_batch(
                "DROP TABLE aircon_runs; DELETE FROM settings; PRAGMA user_version = 10;",
            )
            .unwrap();
            let schedule = json!({ "enabled": true, "latitude": place.0, "longitude": place.1,
                "morning_end_minute": 540, "day_level": 203, "night_level": 102,
                "warm_kelvin": 3000, "cool_kelvin": 5000, "late_night_percent": 50 });
            db.execute(
                "INSERT INTO settings (key, value) VALUES ('light_schedule', ?1)",
                [schedule.to_string()],
            )
            .unwrap();
        }
        let db = home_link::open_db(path.to_str().unwrap()).unwrap();
        let read = |key: &str| -> Option<Value> {
            db.query_row("SELECT value FROM settings WHERE key = ?1", [key], |row| {
                row.get::<_, String>(0)
            })
            .ok()
            .map(|v| serde_json::from_str(&v).unwrap())
        };
        let schedule = read("light_schedule").unwrap();
        assert_eq!(schedule.get("latitude"), None, "{schedule}");
        assert_eq!(
            (&schedule["enabled"], &schedule["morning_end_minute"]),
            (&json!(true), &json!(540))
        );
        let location = read("location");
        assert_eq!(
            location.map(|l| (
                l["latitude"].as_f64().unwrap(),
                l["longitude"].as_f64().unwrap(),
                l["name"].clone()
            )),
            moved.map(|(lat, lon)| (lat, lon, Value::Null))
        );
        let version: i64 = db
            .query_row("PRAGMA user_version", [], |row| row.get(0))
            .unwrap();
        assert_eq!(version, 15);
        drop(db);
        let _ = std::fs::remove_file(&path);
    }
}

// The connection to matterjs-server: every step has a deadline, and each light's result tells
// apart a light not sent to, one that did not answer, matterjs-server's own error and the
// device's refusal.

/// Within this a request returns when matterjs-server takes the connection but never answers
/// the WebSocket upgrade: the three seconds a connection may take to open, and a margin.
const HUNG_WITHIN: Duration = Duration::from_secs(5);

/// The longest a light request may take however slowly matterjs-server answers: the fifteen
/// seconds of its budget, and a margin.
const BUDGET_WITHIN: Duration = Duration::from_secs(16);

async fn within<T>(what: &str, limit: Duration, future: impl Future<Output = T>) -> T {
    tokio::time::timeout(limit, future)
        .await
        .unwrap_or_else(|_| panic!("{what} still running after {limit:?}"))
}

/// Takes every TCP connection, but passes on to `behind` only those `serves` picks by their
/// order, from 0; the rest are held unanswered, as by a matterjs-server whose event loop is stuck.
async fn hanging(behind: Option<SocketAddr>, serves: fn(usize) -> bool) -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let mut held = Vec::new();
        for n in 0.. {
            let (mut stream, _) = listener.accept().await.unwrap();
            match behind.filter(|_| serves(n)) {
                Some(behind) => {
                    tokio::spawn(async move {
                        let mut upstream = tokio::net::TcpStream::connect(behind).await.unwrap();
                        let _ = tokio::io::copy_bidirectional(&mut stream, &mut upstream).await;
                    });
                }
                None => held.push(stream),
            }
        }
    });
    addr
}

/// Records a device by its identifiers alone, without reading matterjs-server; its id.
fn insert_device(db: &rusqlite::Connection, vendor: &str, serial: &str, name: &str) -> i64 {
    db.execute(
        "INSERT INTO devices (vendor, serial_number, name) VALUES (?1, ?2, ?3)",
        rusqlite::params![vendor, serial, name],
    )
    .unwrap();
    db.last_insert_rowid()
}

fn night() -> i64 {
    NIGHT
}

#[tokio::test]
async fn a_matter_server_that_never_answers_the_upgrade_holds_up_no_request_or_loop() {
    let hung = hanging(None, |_| false).await;
    let scratch = Scratch::new("hung");
    let path = scratch.path().join("home-link.db");
    let sql = home_link::open_db(path.to_str().unwrap()).unwrap();
    let home = home_link::Home::new(
        home_link::open_db(path.to_str().unwrap()).unwrap(),
        Some(format!("ws://{hung}/ws")),
    )
    .with_clock(night)
    .with_config(config_from_yaml(
        "aircon:\n  default:\n    cool_above: 25\n    cool_to: 25\nschedules:\n  - at: \"23:00\"\n    on: room\n",
    ))
    .with_schedule_retry(Duration::from_millis(10));
    let app = home.router();
    let light = insert_device(&sql, "Tapo", TAPO, "読書灯");
    let plug = insert_device(&sql, "Plugco", "plug-a", "プラグ");
    insert_device(&sql, "Airco", "ac-1", "エアコン");
    sql.execute(
        "INSERT INTO wifi_networks (ssid, password, for_devices) VALUES ('home-2g', ?1, 1)",
        [PASSWORD],
    )
    .unwrap();
    let room = create_label(&app, json!({ "name": "room" })).await;
    for id in [light, plug] {
        sql.execute(
            "INSERT INTO device_labels (device_id, label_id) VALUES (?1, ?2)",
            rusqlite::params![id, room["id"].as_i64().unwrap()],
        )
        .unwrap();
    }
    home.record_meter(HOT, NIGHT);

    for (method, uri, body, limit) in [
        ("POST", "/api/lights/on".to_owned(), None, HUNG_WITHIN),
        (
            "POST",
            format!("/api/labels/{}/on", room["id"]),
            None,
            HUNG_WITHIN,
        ),
        ("POST", format!("/api/devices/{plug}/on"), None, HUNG_WITHIN),
        (
            "POST",
            "/api/commission".to_owned(),
            Some(commission_body()),
            HUNG_WITHIN,
        ),
        ("GET", "/api/aircon".to_owned(), None, HUNG_WITHIN),
        ("GET", "/api/lights".to_owned(), None, HUNG_WITHIN),
    ] {
        let (status, error) = within(uri.as_str(), limit, call(&app, method, &uri, body)).await;
        if method == "POST" {
            assert_eq!(status, StatusCode::BAD_GATEWAY, "{uri} {error}");
            assert_eq!(error["error"], "matter_server_unreachable", "{uri} {error}");
        }
    }
    // Each minute's label schedules and each ten minutes' adjustments end, so the next comes;
    // a schedule tries three times in all.
    within(
        "label schedules",
        HUNG_WITHIN * 3,
        home.run_schedules(NIGHT),
    )
    .await;
    within(
        "light adjustment",
        HUNG_WITHIN,
        home.adjust(NIGHT, "scheduled"),
    )
    .await;
    within("aircon adjustment", HUNG_WITHIN, home.adjust_aircon(NIGHT)).await;
}

#[tokio::test]
async fn a_matter_server_that_stops_answering_after_the_nodes_holds_up_no_device() {
    let mut nodes = aircon_nodes();
    let mut bulb = wifi_bulb();
    bulb["attributes"]["0/40/15"] = json!("bulb-w");
    nodes.as_array_mut().unwrap().push(bulb);
    let (behind, _, _) = fake_light_server(nodes, Fake::default()).await;
    // Each request reads the nodes on one connection, then opens another to act.
    let hung = hanging(Some(behind), |n| n % 2 == 0).await;
    let (db, sql) = ledger();
    let home = home_link::Home::new(db, Some(format!("ws://{hung}/ws")))
        .with_clock(night)
        .with_config(aircon_config());
    let app = home.router();
    let plug = insert_device(&sql, "Plugco", "plug-a", "プラグ");
    let bulb = insert_device(&sql, "Tapo", "bulb-w", "電球");
    insert_device(&sql, "Airco", "ac-1", "エアコン");
    sql.execute(
        "INSERT INTO wifi_networks (ssid, password, for_devices) VALUES ('iot-2g', ?1, 1)",
        [IOT_PASSWORD],
    )
    .unwrap();

    for uri in [
        format!("/api/devices/{plug}/on"),
        format!("/api/devices/{bulb}/wifi"),
    ] {
        let (status, error) = within(&uri, HUNG_WITHIN, call(&app, "POST", &uri, None)).await;
        assert_eq!(
            (status, &error["error"]),
            (StatusCode::BAD_GATEWAY, &json!("matter_server_unreachable")),
            "{uri} {error}"
        );
    }
    home.record_meter(HOT, NIGHT);
    within("aircon adjustment", HUNG_WITHIN, home.adjust_aircon(NIGHT)).await;
}

/// The line of `logs` holding every one of `parts`.
fn log_line<'a>(logs: &'a str, parts: &[&str]) -> Option<&'a str> {
    logs.lines()
        .find(|line| parts.iter().all(|part| line.contains(part)))
}

fn logged(logs: &Arc<Mutex<Vec<u8>>>) -> String {
    String::from_utf8_lossy(&logs.lock().unwrap()).into_owned()
}

#[tokio::test]
async fn lights_that_all_stay_silent_are_told_from_lights_that_each_miss() {
    let (logs, _guard) = capture_logs();
    let fake = Fake {
        silent: vec![(1, 3), (5, 1)],
        ..Fake::default()
    };
    let (addr, _, _) = fake_light_server(home_nodes(), fake).await;
    let (app, sql) = light_app(addr).await;
    let room = create_label(&app, json!({ "name": "room" })).await;
    for id in [1, 2] {
        assert_eq!(
            assign(&app, &json!({ "id": id }), &[&room]).await.0,
            StatusCode::OK
        );
    }
    drop(sql);

    for uri in [
        "/api/lights/on".to_owned(),
        format!("/api/labels/{}/on", room["id"]),
    ] {
        let (status, body) = call(&app, "POST", &uri, None).await;
        assert_eq!(status, StatusCode::OK, "{uri} {body}");
        assert_eq!(body["none_answered"], true, "{uri} {body}");
        assert_eq!(body["switched"], 0, "{uri} {body}");
    }
    let logs = logged(&logs);
    assert!(
        log_line(
            &logs,
            &["WARN", "matterjs-server answered none of the commands"]
        )
        .is_some(),
        "{logs}"
    );
    assert!(
        log_line(&logs, &["WARN", "node_id=5", "endpoint=1", "no_answer"]).is_some(),
        "{logs}"
    );

    // One light answering is not the server going silent.
    let fake = Fake {
        silent: vec![(1, 3)],
        ..Fake::default()
    };
    let (addr, _, _) = fake_light_server(home_nodes(), fake).await;
    let (app, _) = light_app(addr).await;
    let (status, body) = call(&app, "POST", "/api/lights/on", None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["none_answered"], false, "{body}");
}

#[tokio::test]
async fn matter_server_errors_are_told_from_refusals_and_logged_with_their_details() {
    let (logs, _guard) = capture_logs();
    let fake = Fake {
        server_errors: vec![((5, 1), "Node 5 is not connected")],
        failing: vec![(1, 3)],
        ..Fake::default()
    };
    let (addr, _, _) = fake_light_server(home_nodes(), fake).await;
    let (app, _) = light_app(addr).await;

    let (status, body) = call(&app, "POST", "/api/lights/on", None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let entries: Vec<_> = body["lights"]
        .as_array()
        .unwrap()
        .iter()
        .map(|l| {
            (
                l["node_id"].clone(),
                l["result"].clone(),
                l["reason"].clone(),
                l["details"].clone(),
            )
        })
        .collect();
    assert_eq!(
        entries,
        [
            (
                json!(1),
                json!("no_response"),
                json!("not_connected"),
                Value::Null
            ),
            (
                json!(1),
                json!("failed"),
                json!("refused"),
                json!("failed (status 1)")
            ),
            (
                json!(5),
                json!("failed"),
                json!("server_error"),
                json!("Node 5 is not connected")
            ),
            (
                json!(16),
                json!("no_response"),
                json!("not_connected"),
                Value::Null
            ),
        ],
        "{body}"
    );
    assert_eq!(body["none_answered"], false, "{body}");
    let logs = logged(&logs);
    assert!(
        log_line(
            &logs,
            &[
                "WARN",
                "node_id=5",
                "server_error",
                "Node 5 is not connected"
            ]
        )
        .is_some(),
        "{logs}"
    );
    assert!(
        log_line(&logs, &["WARN", "node_id=1", "endpoint=3", "refused"]).is_some(),
        "{logs}"
    );

    // A plug matterjs-server could not reach did not answer; one that refused failed.
    let fake = Fake {
        server_errors: vec![((20, 1), "Node 20 is not connected")],
        failing: vec![(21, 1)],
        ..Fake::default()
    };
    let (addr, _, _) = fake_light_server(plug_nodes(), fake).await;
    let (db, sql) = ledger();
    let app = home_link::app(db, Some(format!("ws://{addr}/ws")));
    let unreached = insert_device(&sql, "Plugco", "plug-a", "A");
    let refusing = insert_device(&sql, "Plugco", "plug-b", "B");
    let (status, body) = call(&app, "POST", &format!("/api/devices/{unreached}/on"), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        (&body["state"], &body["reason"], &body["details"]),
        (
            &json!("no_response"),
            &json!("server_error"),
            &json!("Node 20 is not connected")
        )
    );
    let (status, body) = call(&app, "POST", &format!("/api/devices/{refusing}/on"), None).await;
    assert_eq!(
        (status, &body["error"]),
        (StatusCode::BAD_GATEWAY, &json!("switch_failed")),
        "{body}"
    );
}

#[tokio::test]
async fn a_light_that_answers_after_the_window_counts_by_the_state_it_reports() {
    let fake = Fake {
        delayed: vec![((5, 1), 3000)],
        ..Fake::default()
    };
    let (addr, _, _) = fake_light_server(home_nodes(), fake).await;
    let (app, _) = light_app(addr).await;

    let (status, body) = within(
        "all on",
        ANSWERED_WITHIN + Duration::from_secs(1),
        call(&app, "POST", "/api/lights/on", None),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["lights"][2]["result"], "switched", "{body}");

    // Silent and already in the state asked for: nothing tells it switched.
    let fake = Fake {
        silent: vec![(5, 1)],
        ..Fake::default()
    };
    let (addr, _, _) = fake_light_server(home_nodes(), fake).await;
    let (app, _) = light_app(addr).await;
    let (status, body) = call(&app, "POST", "/api/lights/off", None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["lights"][2]["result"], "no_response", "{body}");
}

#[tokio::test]
async fn light_requests_answer_within_their_budget_however_slow_the_server() {
    let fake = Fake::default();
    let slow = fake.slow_ms.clone();
    let (addr, _, _) = fake_light_server(tuning_nodes(), fake).await;
    let (_, app, _) = auto_home(addr, Some(night)).await;
    // Every reply just within each step's own limit.
    slow.store(2900, Ordering::Relaxed);

    for uri in ["/api/labels/1/on", "/api/lights/on"] {
        let (status, body) = within(uri, BUDGET_WITHIN, call(&app, "POST", uri, None)).await;
        assert_eq!(status, StatusCode::OK, "{uri} {body}");
    }
}

#[tokio::test]
async fn each_request_is_logged_on_one_line_without_secrets() {
    let (logs, _guard) = capture_logs();
    let app = app();
    call(
        &app,
        "POST",
        "/api/wifi",
        Some(json!({ "ssid": "home-2g", "password": PASSWORD })),
    )
    .await;
    call(&app, "GET", "/api/aircon/runs?since=1791208800", None).await;
    call(&app, "GET", "/api/nothing", None).await;
    door_from(&door_app(Err("unset")), "unlock", PEER).await;

    let logs = logged(&logs);
    assert!(
        log_line(
            &logs,
            &["request", "path=/api/door/unlock", "peer=192.168.1.50"]
        )
        .is_some(),
        "{logs}"
    );
    for (method, path, status) in [
        ("POST", "path=/api/wifi", "status=201"),
        ("GET", "path=/api/aircon/runs", "status=200"),
        ("GET", "path=/api/nothing", "status=404"),
    ] {
        let line = log_line(
            &logs,
            &["request", &format!("method={method}"), path, status, "ms="],
        );
        assert!(line.is_some(), "{method} {path}: {logs}");
    }
    assert!(!logs.contains(PASSWORD), "{logs}");
    assert!(!logs.contains("1791208800"), "query logged: {logs}");
}

/// An Aqara Climate Sensor W100 as matterjs-server served it (2026-11-06), trimmed: temperature
/// on 1, humidity on 2, a button on 3 and its battery on 6.
fn climate_sensor(node: u64, serial: &str, available: bool) -> Value {
    json!({ "node_id": node, "available": available, "attributes": {
        "0/40/1": "Aqara", "0/40/15": serial, "0/40/3": "Aqara Climate Sensor W100",
        "0/29/0": [{ "0": 18, "1": 1 }, { "0": 22, "1": 3 }],
        "1/29/0": [{ "0": 770, "1": 1 }], "1/1026/0": 2833,
        "2/29/0": [{ "0": 775, "1": 1 }], "2/1029/0": 5196,
        "3/29/0": [{ "0": 15, "1": 3 }], "3/59/0": 2,
        "6/29/0": [{ "0": 17, "1": 1 }], "6/47/12": 200,
    }})
}

#[tokio::test]
async fn the_switchbot_meter_takes_a_name() {
    let home = home_link::Home::new(home_link::open_db(":memory:").unwrap(), None)
        .with_meter("B0:E9:FE:00:00:01".into());
    let app = home.router();
    let (_, view) = call(&app, "GET", "/api/meter", None).await;
    assert_eq!(view["name"], Value::Null);
    let (status, view) = call(
        &app,
        "PUT",
        "/api/meter",
        Some(json!({ "name": " リビング " })),
    )
    .await;
    assert_eq!(
        (status, &view["name"]),
        (StatusCode::OK, &json!("リビング")),
        "{view}"
    );
    let (_, view) = call(&app, "GET", "/api/meter", None).await;
    assert_eq!(view["name"], "リビング");
    for name in [json!(""), json!("あ".repeat(101)), json!(3)] {
        let (status, body) = call(&app, "PUT", "/api/meter", Some(json!({ "name": name }))).await;
        assert_eq!(
            (status, &body["error"]),
            (StatusCode::BAD_REQUEST, &json!("invalid_meter")),
            "{name}"
        );
    }
    let (status, view) = call(&app, "PUT", "/api/meter", Some(json!({ "name": null }))).await;
    assert_eq!((status, &view["name"]), (StatusCode::OK, &Value::Null));
}

/// A stand-in for another service: each request's method, path and body as it arrived.
async fn fake_hook(status: StatusCode) -> (String, Arc<Mutex<Vec<(String, String, String)>>>) {
    let received = Arc::new(Mutex::new(Vec::new()));
    let log = received.clone();
    let app = Router::new().fallback(
        move |method: axum::http::Method, uri: axum::http::Uri, body: String| async move {
            log.lock()
                .unwrap()
                .push((method.to_string(), uri.path().to_owned(), body));
            status
        },
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (format!("http://{addr}"), received)
}

/// Runs the routine `name`, percent-encoded as a client sends it.
async fn run_scene(app: &Router, name: &str, body: Option<Value>) -> (StatusCode, Value) {
    let path = name.bytes().fold(String::new(), |mut path, byte| {
        let _ = write!(path, "%{byte:02X}");
        path
    });
    call(app, "POST", &format!("/api/scenes/{path}/run"), body).await
}

/// Each step a run reports: how it is written and how it went.
fn step_results(body: &Value) -> Vec<(&str, &str)> {
    body["steps"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| (s["step"].as_str().unwrap(), s["result"].as_str().unwrap()))
        .collect()
}

#[tokio::test]
async fn scenes_default_empty_and_load_from_yaml_config_with_reload() {
    let app = app();
    let (status, view) = call(&app, "GET", "/api/scenes", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(view["yaml"], "");
    assert_eq!(view["scenes"], json!([]));
    // PUT /api/scenes was retired in favour of the YAML config file.
    assert_eq!(
        call(&app, "PUT", "/api/scenes", Some(json!({ "yaml": "" })))
            .await
            .0,
        StatusCode::METHOD_NOT_ALLOWED
    );
    // Without a config file, reload reports 409 conflict.
    let (status, err) = call(&app, "POST", "/api/reload", None).await;
    assert_eq!(
        (status, &err["error"]),
        (StatusCode::CONFLICT, &json!("config_not_configured"))
    );

    let scratch = Scratch::new("config-reload");
    let config_path = scratch.path().join("home-link.yaml");
    let yaml = "# 朝の分\nscenes:\n  おはよう:\n    - on: room # 全部\n";
    std::fs::write(&config_path, yaml).unwrap();
    let home = home_link::Home::new(home_link::open_db(":memory:").unwrap(), None)
        .with_config_file(config_path.clone())
        .expect("valid config file");
    let app = home.router();

    let (status, read) = call(&app, "GET", "/api/scenes", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        (&read["yaml"], &read["scenes"]),
        (
            &json!(yaml),
            &json!([{ "name": "おはよう", "steps": ["on: room"] }])
        )
    );
    let (status, cfg) = call(&app, "GET", "/api/config", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(cfg["configured"], true);
    assert_eq!(cfg["yaml"], yaml);

    // Writing invalid YAML and reloading keeps the previous config intact.
    std::fs::write(&config_path, "scenes:\n  おはよう:\n    - door: open\n").unwrap();
    let (status, refused) = call(&app, "POST", "/api/reload", None).await;
    assert_eq!(
        (status, &refused["error"]),
        (StatusCode::BAD_REQUEST, &json!("invalid_config"))
    );
    assert_eq!(call(&app, "GET", "/api/scenes", None).await.1["yaml"], yaml);

    // Valid edit reloads immediately.
    let updated = "scenes:\n  おやすみ:\n    - door: lock\n";
    std::fs::write(&config_path, updated).unwrap();
    let (status, reloaded) = call(&app, "POST", "/api/reload", None).await;
    assert_eq!(status, StatusCode::OK, "{reloaded}");
    assert_eq!(
        (&reloaded["reloaded"], &reloaded["scenes"]),
        (&json!(true), &json!(1))
    );
    assert_eq!(
        call(&app, "GET", "/api/scenes", None).await.1["scenes"],
        json!([{ "name": "おやすみ", "steps": ["door: lock"] }])
    );

    let (status, missing) = run_scene(&app, "帰宅", None).await;
    assert_eq!(
        (status, &missing["error"]),
        (StatusCode::NOT_FOUND, &json!("scene_not_found")),
        "{missing}"
    );
}

#[tokio::test]
async fn a_scene_runs_its_steps_in_order_and_tells_how_each_went() {
    let (addr, commands, _) = fake_light_server(aircon_nodes(), Fake::default()).await;
    let (candy_house, locks) = fake_candy_house(StatusCode::OK).await;
    let (hook, hooked) = fake_hook(StatusCode::OK).await;
    let (refusing, _) = fake_hook(StatusCode::INTERNAL_SERVER_ERROR).await;
    let (db, sql) = ledger();
    let yaml = format!(
        "scenes:
  外出:
    - on: 居間
    - off: 居間
    - door: lock
    - http: POST {hook}/todos/notify
      body: {{ to: discord }}
    - http: GET {hook}/plain
    - on: 無い
    - sleep: desk
    - http: POST {refusing}/x
    - http: POST http://127.0.0.1:1/x
"
    );
    let app = home_link::Home::new(db, Some(format!("ws://{addr}/ws")))
        .with_clock(|| 1_791_856_659)
        .with_sesame(sesame_config(&candy_house))
        .with_config(config_from_yaml(&yaml))
        .router();
    let plug = add_device(
        &app,
        &sql,
        json!({ "vendor": "Plugco", "serial_number": "plug-a" }),
    )
    .await;
    let label = create_label(&app, json!({ "name": "居間" })).await;
    assert_eq!(assign(&app, &plug, &[&label]).await.0, StatusCode::OK);

    let (status, run) = run_scene(&app, "外出", None).await;
    assert_eq!(status, StatusCode::OK, "{run}");
    assert_eq!(
        (&run["scene"], &run["status"], &run["failed"]),
        (&json!("外出"), &json!("done"), &json!(4)),
        "{run}"
    );
    assert_eq!(
        step_results(&run),
        [
            ("on: 居間", "ok"),
            ("off: 居間", "ok"),
            ("door: lock", "ok"),
            (&*format!("http: POST {hook}/todos/notify"), "ok"),
            (&*format!("http: GET {hook}/plain"), "ok"),
            ("on: 無い", "failed"),
            ("sleep: desk", "failed"),
            (&*format!("http: POST {refusing}/x"), "failed"),
            ("http: POST http://127.0.0.1:1/x", "failed"),
        ]
    );
    let errors: Vec<&Value> = run["steps"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|s| s.get("error"))
        .collect();
    assert_eq!(
        errors,
        [
            "label_not_found",
            "pc_not_connected",
            "http_refused",
            "http_unreachable"
        ]
    );
    assert_eq!(run["steps"][7]["message"], "HTTP 500 が返りました");

    // The plug went on, then off; the door was locked once; the hook got both requests.
    assert_eq!(aircon_writes_to(&commands, 20), ["On", "Off"]);
    let locks = locks.lock().unwrap().clone();
    assert_eq!(locks.len(), 1);
    assert_eq!(locks[0].2["cmd"], 82);
    assert_eq!(
        *hooked.lock().unwrap(),
        [
            (
                "POST".to_owned(),
                "/todos/notify".to_owned(),
                r#"{"to":"discord"}"#.to_owned()
            ),
            ("GET".to_owned(), "/plain".to_owned(), String::new()),
        ]
    );
}

/// A place and the phone's fix about `north` metres north of it.
const HOME: (f64, f64) = (34.0, 132.0);

fn fix(north: f64, accuracy: f64, age_ms: u64) -> Value {
    json!({ "latitude": HOME.0 + north / 111_195.0, "longitude": HOME.1, "accuracy": accuracy, "age_ms": age_ms })
}

#[tokio::test]
#[allow(clippy::too_many_lines, reason = "one scenario, step after step")]
async fn a_near_step_waits_for_a_registered_phone_near_the_pinned_home() {
    let (candy_house, unlocks) = fake_candy_house(StatusCode::OK).await;
    let (hook, hooked) = fake_hook(StatusCode::OK).await;
    let yaml = format!(
        "scenes:\n  帰宅:\n    - http: POST {hook}/before\n    - near: 100\n      wait: 20\n    - door: unlock\n    - http: POST {hook}/after\n"
    );
    let app = home_link::Home::new(home_link::open_db(":memory:").unwrap(), None)
        .with_clock(|| 1_791_856_659)
        .with_sesame(sesame_config(&candy_house))
        .with_config(config_from_yaml(&yaml))
        .router();
    let phone = "3f2b6c1e-9a4d-4c55-8d1f-0e6a7b9c2d10";
    let waiting = |run: &Value| {
        (
            run["status"].clone(),
            run["next"].clone(),
            run["wait"].clone(),
            run["reason"].clone(),
        )
    };
    let at_gate = |reason: &str| (json!("waiting"), json!(1), json!(20), json!(reason));
    let resume = |location: Value| json!({ "from": 1, "phone": phone, "location": location });

    // Pressed where no phone tells its place, as on the admin screen: the steps before the
    // wait run, the door stays shut.
    let (status, run) = run_scene(&app, "帰宅", None).await;
    assert_eq!(status, StatusCode::OK, "{run}");
    assert_eq!(waiting(&run), at_gate("no_phone"), "{run}");
    assert_eq!(
        step_results(&run),
        [(&*format!("http: POST {hook}/before"), "ok")]
    );

    // A phone that is not registered opens nothing, wherever it is.
    let (_, run) = run_scene(&app, "帰宅", Some(resume(fix(10.0, 5.0, 0)))).await;
    assert_eq!(waiting(&run), at_gate("phone_not_registered"), "{run}");
    assert_eq!(step_results(&run), []);
    let (status, registered) = call(
        &app,
        "PUT",
        &format!("/api/phones/{phone}"),
        Some(json!({ "name": " Pixel 9 " })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{registered}");
    assert_eq!(
        registered,
        json!({ "id": phone, "name": "Pixel 9", "registered_at": 1_791_856_659 })
    );
    assert_eq!(
        call(&app, "GET", "/api/phones", None).await.1,
        json!([registered])
    );

    // Nor without the home's place pinned.
    let (_, run) = run_scene(&app, "帰宅", Some(resume(fix(10.0, 5.0, 0)))).await;
    assert_eq!(waiting(&run), at_gate("home_not_set"), "{run}");
    let pin = json!({ "latitude": HOME.0, "longitude": HOME.1 });
    let (status, location) = call(&app, "PUT", "/api/location", Some(json!({ "pin": pin }))).await;
    assert_eq!(
        (status, &location["pin"]),
        (StatusCode::OK, &pin),
        "{location}"
    );

    // A registered phone with no fix yet, far, unsure or with an old fix waits on.
    let (_, run) = run_scene(&app, "帰宅", Some(json!({ "from": 1, "phone": phone }))).await;
    assert_eq!(waiting(&run), at_gate("no_location"), "{run}");
    for (location, reason) in [
        (fix(101.0, 5.0, 0), "far"),
        (fix(10.0, 101.0, 0), "vague"),
        (fix(10.0, 5.0, 60_001), "stale"),
    ] {
        let (status, run) = run_scene(&app, "帰宅", Some(resume(location))).await;
        assert_eq!(status, StatusCode::OK, "{run}");
        assert_eq!(waiting(&run), at_gate(reason), "{run}");
    }
    let (_, run) = run_scene(&app, "帰宅", Some(resume(fix(250.0, 5.0, 0)))).await;
    assert_eq!(run["distance"], 250.0, "{run}");
    assert!(unlocks.lock().unwrap().is_empty());
    assert_eq!(hooked.lock().unwrap().len(), 1);

    // Within 100 m the wait ends: the door opens and the rest runs, the steps before it not again.
    let (status, run) = run_scene(&app, "帰宅", Some(resume(fix(99.0, 20.0, 60_000)))).await;
    assert_eq!(status, StatusCode::OK, "{run}");
    assert_eq!(
        (&run["status"], &run["failed"], run.get("next")),
        (&json!("done"), &json!(0), None),
        "{run}"
    );
    assert_eq!(
        step_results(&run),
        [
            ("near: 100", "ok"),
            ("door: unlock", "ok"),
            (&*format!("http: POST {hook}/after"), "ok")
        ]
    );
    assert_eq!(run["steps"][0]["distance"], 99.0);
    let unlocked = unlocks.lock().unwrap().clone();
    assert_eq!(unlocked.len(), 1);
    assert_eq!(unlocked[0].2["cmd"], 83);
    let paths: Vec<String> = hooked.lock().unwrap().iter().map(|h| h.1.clone()).collect();
    assert_eq!(paths, ["/before", "/after"]);

    // What is no run is refused before anything is sent.
    for body in [
        json!({ "from": 4 }),
        json!({ "from": -1 }),
        // Past the wait: only the step waited at is one to go on from.
        json!({ "from": 2, "phone": phone, "location": fix(10.0, 5.0, 0) }),
        json!({ "from": 3 }),
        json!({ "phone": 3 }),
        json!({ "phone": phone, "location": { "latitude": 91, "longitude": 0, "accuracy": 1, "age_ms": 0 } }),
        json!({ "phone": phone, "location": { "latitude": 0, "longitude": 181, "accuracy": 1, "age_ms": 0 } }),
        json!({ "phone": phone, "location": { "latitude": 0, "longitude": 0, "accuracy": -1, "age_ms": 0 } }),
        json!({ "phone": phone, "location": { "latitude": 0 } }),
    ] {
        let (status, refused) = run_scene(&app, "帰宅", Some(body.clone())).await;
        assert_eq!(
            (status, &refused["error"]),
            (StatusCode::BAD_REQUEST, &json!("invalid_run")),
            "{body}"
        );
    }
    assert_eq!(hooked.lock().unwrap().len(), 2);

    // A phone removed opens nothing again.
    let uri = format!("/api/phones/{phone}");
    assert_eq!(
        call(&app, "DELETE", &uri, None).await.0,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        call(&app, "DELETE", &uri, None).await.0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(call(&app, "GET", "/api/phones", None).await.1, json!([]));
    let (_, run) = run_scene(&app, "帰宅", Some(resume(fix(10.0, 5.0, 0)))).await;
    assert_eq!(waiting(&run), at_gate("phone_not_registered"), "{run}");
    assert_eq!(unlocks.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn phones_and_the_pin_are_checked_and_the_pin_outlives_the_address() {
    let app = app();
    for (id, name) in [
        ("short", json!("a")),
        ("has space in the id 0123456789", json!("a")),
        ("3f2b6c1e-9a4d-4c55-8d1f-0e6a7b9c2d10", json!("")),
        ("3f2b6c1e-9a4d-4c55-8d1f-0e6a7b9c2d10", json!(3)),
    ] {
        let uri = format!("/api/phones/{}", id.replace(' ', "%20"));
        let (status, refused) = call(&app, "PUT", &uri, Some(json!({ "name": name }))).await;
        assert_eq!(
            (status, &refused["error"]),
            (StatusCode::BAD_REQUEST, &json!("invalid_phone")),
            "{id} {name}"
        );
    }
    // Registering again renames, and keeps when it was first registered.
    let uri = "/api/phones/3f2b6c1e-9a4d-4c55-8d1f-0e6a7b9c2d10";
    let (_, first) = call(&app, "PUT", uri, Some(json!({ "name": "Pixel" }))).await;
    let (_, again) = call(&app, "PUT", uri, Some(json!({ "name": "Pixel 9" }))).await;
    assert_eq!(
        (&again["name"], &again["registered_at"]),
        (&json!("Pixel 9"), &first["registered_at"])
    );
    assert_eq!(
        call(&app, "GET", "/api/phones", None).await.1,
        json!([again])
    );

    let (_, location) = call(&app, "GET", "/api/location", None).await;
    assert_eq!(location["pin"], Value::Null);
    for pin in [
        json!({ "latitude": 91, "longitude": 0 }),
        json!({ "latitude": 0, "longitude": -181 }),
        json!({ "latitude": "34", "longitude": 132 }),
        json!(3),
    ] {
        let (status, refused) =
            call(&app, "PUT", "/api/location", Some(json!({ "pin": pin }))).await;
        assert_eq!(
            (status, &refused["error"]),
            (StatusCode::BAD_REQUEST, &json!("invalid_location")),
            "{pin}"
        );
    }
    let pin = json!({ "latitude": 34.25, "longitude": 132.5 });
    let (status, location) = call(&app, "PUT", "/api/location", Some(json!({ "pin": pin }))).await;
    assert_eq!((status, &location["pin"]), (StatusCode::OK, &pin));
    // The place the weather is asked for stays the address's.
    assert_eq!(location["latitude"], 35.6895);
    let (status, location) = call(&app, "PUT", "/api/location", Some(json!({ "pin": null }))).await;
    assert_eq!((status, &location["pin"]), (StatusCode::OK, &Value::Null));
}

#[tokio::test]
async fn an_aircon_switched_off_is_left_off_until_it_is_switched_on() {
    let mut nodes = aircon_nodes();
    nodes
        .as_array_mut()
        .unwrap()
        .push(climate_sensor(88, "w100-1", true));
    let (addr, commands, _) = fake_light_server(nodes, Fake::default()).await;
    let (db, sql) = ledger();
    let home = home_link::Home::new(db, Some(format!("ws://{addr}/ws")))
        .with_clock(|| NIGHT)
        .with_config(aircon_config());
    let app = home.router();
    let aircon = add_device(
        &app,
        &sql,
        json!({ "vendor": "Airco", "serial_number": "ac-1", "name": "エアコン" }),
    )
    .await;
    let sensor = add_device(
        &app,
        &sql,
        json!({ "vendor": "Aqara", "serial_number": "w100-1" }),
    )
    .await;
    let bedroom = create_label(&app, json!({ "name": "bedroom" })).await;
    let all = create_label(&app, json!({ "name": "空調" })).await;
    assert_eq!(
        assign(&app, &aircon, &[&bedroom, &all]).await.0,
        StatusCode::OK
    );
    assert_eq!(assign(&app, &sensor, &[&bedroom]).await.0, StatusCode::OK);
    let last = |view: &Value| {
        let run = &view["runs"][0];
        (run["result"].clone(), run["reason"].clone())
    };
    let held = (
        json!("held"),
        json!("切ってあるため、入れるまで自動では動かしません"),
    );

    // At 28.33℃ it cools.
    home.adjust_aircon(NIGHT).await;
    assert_eq!(aircon_writes(&commands), cool(25, 2600));
    commands.lock().unwrap().clear();

    // Off by a label of its, it is left off however hot the room is, across a restart's read.
    assert_eq!(label_op(&app, &all, "off").await.0, StatusCode::OK);
    assert_eq!(aircon_writes(&commands), ["Off"]);
    commands.lock().unwrap().clear();
    home.adjust_aircon(NIGHT + 600).await;
    assert!(aircon_writes(&commands).is_empty());
    assert_eq!(last(&call(&app, "GET", "/api/aircon", None).await.1), held);

    // On by any label of its, the sensor drives it again.
    assert_eq!(label_op(&app, &bedroom, "on").await.0, StatusCode::OK);
    assert_eq!(aircon_writes(&commands), ["On"]);
    commands.lock().unwrap().clear();
    home.adjust_aircon(NIGHT + 1200).await;
    assert_eq!(
        last(&call(&app, "GET", "/api/aircon", None).await.1).0,
        "unchanged"
    );

    // Its own switch holds and releases it the same.
    let switch = |op: &'static str| {
        let uri = format!("/api/devices/{}/{op}", aircon["id"]);
        let app = app.clone();
        async move { call(&app, "POST", &uri, None).await.0 }
    };
    assert_eq!(switch("off").await, StatusCode::OK);
    commands.lock().unwrap().clear();
    home.adjust_aircon(NIGHT + 1800).await;
    assert!(aircon_writes(&commands).is_empty());
    assert_eq!(last(&call(&app, "GET", "/api/aircon", None).await.1), held);
    assert_eq!(switch("on").await, StatusCode::OK);
    commands.lock().unwrap().clear();
    home.adjust_aircon(NIGHT + 2400).await;
    assert_eq!(
        last(&call(&app, "GET", "/api/aircon", None).await.1).0,
        "unchanged"
    );
}

#[tokio::test]
async fn mcp_reads_and_runs_configured_scenes() {
    let (hook, hooked) = fake_hook(StatusCode::OK).await;
    let yaml = format!("scenes:\n  おはよう:\n    - http: POST {hook}/todos\n");
    let home = home_link::Home::new(home_link::open_db(":memory:").unwrap(), None)
        .with_config(config_from_yaml(&yaml));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let router = home.router();
    tokio::spawn(async move {
        axum::serve(
            listener,
            router.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await
        .unwrap();
    });
    let client = reqwest::Client::new();
    let tool = |name: &'static str, arguments: Value| {
        let (client, base) = (client.clone(), base.clone());
        async move {
            let message = json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call",
                "params": { "name": name, "arguments": arguments } });
            tool_result(&mcp(&client, &base, message).await.1)
        }
    };

    let (scenes, failed) = tool("get_scenes", json!({})).await;
    assert_eq!((&scenes["yaml"], failed), (&json!(yaml), false));
    assert_eq!(scenes["scenes"][0]["name"], "おはよう");

    let (run, failed) = tool("run_scene", json!({ "name": "おはよう" })).await;
    assert_eq!((&run["status"], failed), (&json!("done"), false), "{run}");
    assert_eq!(hooked.lock().unwrap().len(), 1);
    let (missing, failed) = tool("run_scene", json!({ "name": "無い" })).await;
    assert_eq!(
        (&missing["error"], failed),
        (&json!("scene_not_found"), true)
    );
}

#[tokio::test]
async fn aircon_is_disabled_by_default_and_respects_per_label_rules() {
    let mut nodes = aircon_nodes();
    nodes.as_array_mut().unwrap().extend([
        json!({ "node_id": 41, "available": true, "attributes": {
            "0/40/1": "Airco", "0/40/15": "ac-2", "0/40/3": "Room Air Conditioner",
            "0/29/0": [{ "0": 22, "1": 1 }],
            "1/29/0": [{ "0": 114, "1": 1 }], "1/6/0": false,
            "1/513/28": 3, "1/513/17": 2600, "1/513/18": 2000, "1/514/0": 0,
        }}),
        climate_sensor(88, "w100-1", true),
    ]);
    let (addr, commands, _) = fake_light_server(nodes, Fake::default()).await;

    let setup = |config: Option<std::path::PathBuf>| async move {
        let (db, sql) = ledger();
        let home = home_link::Home::new(db, Some(format!("ws://{addr}/ws"))).with_clock(|| NIGHT);
        let home = match config {
            Some(path) => home.with_config_file(path).unwrap(),
            None => home,
        };
        let app = home.router();
        let ac1 = add_device(
            &app,
            &sql,
            json!({ "vendor": "Airco", "serial_number": "ac-1", "name": "寝室のエアコン" }),
        )
        .await;
        let ac2 = add_device(
            &app,
            &sql,
            json!({ "vendor": "Airco", "serial_number": "ac-2", "name": "客室のエアコン" }),
        )
        .await;
        let sensor = add_device(
            &app,
            &sql,
            json!({ "vendor": "Aqara", "serial_number": "w100-1", "name": "温湿度計" }),
        )
        .await;
        let bedroom = create_label(&app, json!({ "name": "bedroom" })).await;
        let guest = create_label(&app, json!({ "name": "guest" })).await;
        assert_eq!(assign(&app, &ac1, &[&bedroom]).await.0, StatusCode::OK);
        assert_eq!(assign(&app, &ac2, &[&guest]).await.0, StatusCode::OK);
        assert_eq!(
            assign(&app, &sensor, &[&bedroom, &guest]).await.0,
            StatusCode::OK
        );
        (home, app)
    };

    // Without config, aircon automation is disabled and sends nothing.
    let (home, app) = setup(None).await;
    home.adjust_aircon(NIGHT).await;
    assert!(aircon_writes(&commands).is_empty());
    assert!(aircon_writes_to(&commands, 41).is_empty());
    let (_, view) = call(&app, "GET", "/api/aircon", None).await;
    assert_eq!(view["aircons"][0]["rule"], Value::Null);
    assert_eq!(view["runs"][0]["result"], "disabled");

    // With per-label rules: bedroom cools to 27℃, guest is explicitly disabled via {}.
    let scratch = Scratch::new("aircon-rules");
    let cfg_path = scratch.path().join("home-link.yaml");
    std::fs::write(
        &cfg_path,
        r"
aircon:
  default:
    cool_above: 25.0
    cool_to: 25
  bedroom:
    cool_above: 27.0
    cool_to: 27
  guest: {}
",
    )
    .unwrap();
    let (home, app) = setup(Some(cfg_path)).await;
    home.adjust_aircon(NIGHT).await;
    assert_eq!(aircon_writes(&commands), cool(27, 2600));
    assert!(aircon_writes_to(&commands, 41).is_empty());
    let (_, view) = call(&app, "GET", "/api/aircon", None).await;
    assert_eq!(view["aircons"][0]["rule"]["cool_to"], 27);
    assert_eq!(view["aircons"][1]["rule"], Value::Null);
}

#[tokio::test]
async fn devices_report_setup_code_kind_without_exposing_raw_codes_in_list() {
    let (app, sql) = ledger_app();
    let qr = add_device(&app, &sql, json!({ "qr_payload": QR })).await;
    let manual = add_device(&app, &sql, json!({ "manual_code": MANUAL, "name": "電球" })).await;
    let none = add_device(
        &app,
        &sql,
        json!({ "vendor": "Tapo", "serial_number": TAPO, "name": "コードなし" }),
    )
    .await;

    assert_eq!(qr["setup_code_kind"], "qr");
    assert_eq!(manual["setup_code_kind"], "manual");
    assert_eq!(none["setup_code_kind"], Value::Null);

    let (status, devices) = call(&app, "GET", "/api/devices", None).await;
    assert_eq!(status, StatusCode::OK);
    let kinds: Vec<_> = devices
        .as_array()
        .unwrap()
        .iter()
        .map(|d| d["setup_code_kind"].clone())
        .collect();
    assert_eq!(kinds, vec![json!("qr"), json!("manual"), Value::Null]);
    assert!(!devices.to_string().contains("Y.K9042C00"));
    assert!(!devices.to_string().contains("3497"));
}

#[tokio::test]
async fn create_device_upgrades_manual_code_to_matching_qr_without_downgrading_qr() {
    let app = app();
    let (status, first) = scan(&app, json!({ "manual_code": MANUAL })).await;
    assert_eq!(status, StatusCode::CREATED, "{first}");
    let id = first["device"]["id"].as_i64().unwrap();
    assert_eq!(first["device"]["setup_code_kind"], "manual");
    assert_eq!(first["device"]["vendor_id"], Value::Null);

    // Scanning the matching QR payload upgrades the stored code to MT: and fills VID/PID.
    let (status, upgraded) = scan(&app, json!({ "qr_payload": QR })).await;
    assert_eq!(status, StatusCode::OK, "{upgraded}");
    assert_eq!(upgraded["registered"], false);
    assert_eq!(upgraded["device"]["id"], id);
    assert_eq!(upgraded["device"]["setup_code_kind"], "qr");
    assert_eq!(upgraded["device"]["vendor_id"], 0xFFF1);
    assert_eq!(upgraded["device"]["product_id"], 0x8000);

    let (_, stored) = call(&app, "GET", &format!("/api/devices/{id}"), None).await;
    assert_eq!(stored["qr_payload"], QR);

    // Re-entering the manual code keeps the QR payload.
    let (status, kept) = scan(&app, json!({ "manual_code": MANUAL })).await;
    assert_eq!(status, StatusCode::OK, "{kept}");
    assert_eq!(kept["device"]["id"], id);
    assert_eq!(kept["device"]["setup_code_kind"], "qr");
    let (_, stored) = call(&app, "GET", &format!("/api/devices/{id}"), None).await;
    assert_eq!(stored["qr_payload"], QR);
}

#[tokio::test]
async fn commissioning_overwrites_stale_setup_code_and_upgrades_manual_to_qr() {
    const EXPIRED: &str = "10482735974";

    // connect_row: merging a scanned permanent QR into a row with an expired temporary code
    // replaces the expired code with the new QR and populates VID/PID.
    let (addr, _, _) = fake_matter(
        server_info(true, false),
        Commission::Node(tapo_node()),
        json!({}),
    )
    .await;
    let (db, sql) = ledger();
    let app = commissioning_app(addr, db);
    let old = add_device(
        &app,
        &sql,
        json!({ "vendor": "Tapo", "serial_number": TAPO, "name": "キッチン1", "manual_code": EXPIRED }),
    )
    .await;
    let (_, scanned) = scan(&app, json!({ "qr_payload": QR })).await;
    let (status, body) = connect(&app, &scanned["device"]["id"]).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["device"]["id"], old["id"]);
    assert_eq!(body["device"]["setup_code_kind"], "qr");
    assert_eq!(body["device"]["vendor_id"], 0xFFF1);
    assert_eq!(body["device"]["product_id"], 0x8000);
    let (_, stored) = call(&app, "GET", &format!("/api/devices/{}", old["id"]), None).await;
    assert_eq!(stored["qr_payload"], QR);

    // record (POST /api/commission): same-device manual code does not downgrade existing QR.
    let (status, body) = call(
        &app,
        "POST",
        "/api/commission",
        Some(json!({ "manual_code": MANUAL, "name": "別名" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["device"]["id"], old["id"]);
    assert_eq!(body["device"]["setup_code_kind"], "qr");
    let (_, stored) = call(&app, "GET", &format!("/api/devices/{}", old["id"]), None).await;
    assert_eq!(stored["qr_payload"], QR);

    // record (POST /api/commission): a new successful code with a different SetupKey replaces it.
    let (status, body) = call(
        &app,
        "POST",
        "/api/commission",
        Some(json!({ "manual_code": EXPIRED, "name": "" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["device"]["id"], old["id"]);
    assert_eq!(body["device"]["setup_code_kind"], "manual");
    let (_, stored) = call(&app, "GET", &format!("/api/devices/{}", old["id"]), None).await;
    assert_eq!(stored["manual_code"], EXPIRED);

    // record (POST /api/commission): upgrading back to QR fills VID/PID again.
    let (status, body) = call(
        &app,
        "POST",
        "/api/commission",
        Some(json!({ "qr_payload": QR, "name": "" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["device"]["setup_code_kind"], "qr");
    assert_eq!(body["device"]["vendor_id"], 0xFFF1);
    assert_eq!(body["device"]["product_id"], 0x8000);
}

#[tokio::test]
async fn devices_accept_setup_code_registration_and_replacement_via_patch() {
    const OTHER_MANUAL: &str = "10482735974";
    let (app, sql) = ledger_app();
    let first = add_device(
        &app,
        &sql,
        json!({ "vendor": "Uascent", "serial_number": "S-1", "name": "廊下" }),
    )
    .await;
    let second = add_device(
        &app,
        &sql,
        json!({ "vendor": "Uascent", "serial_number": "S-2", "name": "玄関" }),
    )
    .await;
    let first_uri = format!("/api/devices/{}", first["id"]);
    let second_uri = format!("/api/devices/{}", second["id"]);

    // Register a manual code on a codeless device.
    let (status, updated) = call(
        &app,
        "PATCH",
        &first_uri,
        Some(json!({ "manual_code": "3497-011-2332" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{updated}");
    assert_eq!(updated["setup_code_kind"], "manual");
    let (_, stored) = call(&app, "GET", &first_uri, None).await;
    assert_eq!(stored["manual_code"], MANUAL);

    // Replace on the same row with its matching QR payload.
    let (status, updated) =
        call(&app, "PATCH", &first_uri, Some(json!({ "qr_payload": QR }))).await;
    assert_eq!(status, StatusCode::OK, "{updated}");
    assert_eq!(updated["setup_code_kind"], "qr");
    assert_eq!(updated["vendor_id"], 0xFFF1);
    assert_eq!(updated["product_id"], 0x8000);

    // Another row claiming the same SetupKey (via QR or manual) is rejected with 409.
    for body in [
        json!({ "qr_payload": QR }),
        json!({ "manual_code": MANUAL }),
    ] {
        let (status, error) = call(&app, "PATCH", &second_uri, Some(body)).await;
        assert_eq!(
            (status, error["error"].as_str()),
            (StatusCode::CONFLICT, Some("duplicate_setup_code")),
            "{error}"
        );
    }

    // Replacing with a different manual code clears stale QR VID/PID.
    let (status, updated) = call(
        &app,
        "PATCH",
        &first_uri,
        Some(json!({ "manual_code": OTHER_MANUAL })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{updated}");
    assert_eq!(updated["setup_code_kind"], "manual");
    assert_eq!(updated["vendor_id"], Value::Null);
    assert_eq!(updated["product_id"], Value::Null);

    // Validation errors.
    for (body, expected) in [
        (json!({ "qr_payload": "not-a-qr" }), "invalid_qr_payload"),
        (
            json!({ "manual_code": "12345678901" }),
            "invalid_manual_code",
        ),
        (
            json!({ "qr_payload": QR, "manual_code": MANUAL }),
            "missing_setup_code",
        ),
        (json!({ "qr_payload": 123 }), "invalid_device_update"),
    ] {
        let (status, error) = call(&app, "PATCH", &first_uri, Some(body)).await;
        assert_eq!(
            (status, error["error"].as_str()),
            (StatusCode::BAD_REQUEST, Some(expected)),
            "{error}"
        );
    }
}

#[derive(Clone, Copy)]
enum InterviewMode {
    Recover,
    StillOffline,
    Error,
    Silent,
}

async fn fake_interview_server(
    mode: Arc<Mutex<InterviewMode>>,
) -> (SocketAddr, Arc<Mutex<Vec<Value>>>) {
    let nodes = Arc::new(Mutex::new(vec![json!({
        "node_id": 9,
        "available": false,
        "attributes": {
            "0/40/1": "Tapo",
            "0/40/15": TAPO,
            "0/40/3": "Smart Bulb",
        }
    })]));
    let commands = Arc::new(Mutex::new(Vec::<Value>::new()));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let seen = commands.clone();
    tokio::spawn(async move {
        loop {
            let (stream, _) = listener.accept().await.unwrap();
            let mut ws = tokio_tungstenite::accept_async(stream).await.unwrap();
            ws.send(Message::text(server_info(false, false).to_string()))
                .await
                .unwrap();
            while let Some(Ok(Message::Text(text))) = ws.next().await {
                let command: Value = serde_json::from_str(&text).unwrap();
                seen.lock().unwrap().push(command.clone());
                let id = command["message_id"].clone();
                let reply = match command["command"].as_str().unwrap() {
                    "get_nodes" => {
                        json!({ "message_id": id, "result": nodes.lock().unwrap().clone() })
                    }
                    "interview_node" => match *mode.lock().unwrap() {
                        InterviewMode::Recover => {
                            if let Some(node) = nodes.lock().unwrap().first_mut() {
                                node["available"] = json!(true);
                            }
                            json!({ "message_id": id, "result": null })
                        }
                        InterviewMode::StillOffline => json!({ "message_id": id, "result": null }),
                        InterviewMode::Error => json!({
                            "message_id": id,
                            "error_code": 1,
                            "details": "Node 9 is not reachable",
                        }),
                        InterviewMode::Silent => continue,
                    },
                    other => panic!("unexpected command {other}"),
                };
                ws.send(Message::text(reply.to_string())).await.unwrap();
            }
        }
    });
    (addr, commands)
}

#[tokio::test]
async fn reconnect_device_interviews_node_and_reports_outcome() {
    let mode = Arc::new(Mutex::new(InterviewMode::Recover));
    let (addr, commands) = fake_interview_server(mode.clone()).await;

    let (db, sql) = ledger();
    let app = home_link::Home::new(db, Some(format!("ws://{addr}/ws")))
        .with_reconnect_timeout(Duration::from_millis(200))
        .router();
    let bulb = add_device(
        &app,
        &sql,
        json!({ "vendor": "Tapo", "serial_number": TAPO, "name": "寝室" }),
    )
    .await;
    let unconnected = add_device(
        &app,
        &sql,
        json!({ "vendor": "Tapo", "serial_number": "MISSING", "name": "未接続" }),
    )
    .await;
    let bulb_uri = format!("/api/devices/{}/reconnect", bulb["id"]);
    let missing_uri = format!("/api/devices/{}/reconnect", unconnected["id"]);

    // Unconnected device (no node on matterjs-server) returns 409 not_connected.
    let (status, error) = call(&app, "POST", &missing_uri, None).await;
    assert_eq!(
        (status, error["error"].as_str()),
        (StatusCode::CONFLICT, Some("not_connected")),
        "{error}"
    );

    // Still offline, server error, or timeout all report 504 no_response.
    for failure_mode in [
        InterviewMode::StillOffline,
        InterviewMode::Error,
        InterviewMode::Silent,
    ] {
        *mode.lock().unwrap() = failure_mode;
        let (status, error) = call(&app, "POST", &bulb_uri, None).await;
        assert_eq!(
            (status, error["error"].as_str()),
            (StatusCode::GATEWAY_TIMEOUT, Some("no_response")),
            "{error}"
        );
    }

    // Successful recovery -> 200 OK with updated connected device.
    *mode.lock().unwrap() = InterviewMode::Recover;
    let (status, body) = call(&app, "POST", &bulb_uri, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["device"]["id"], bulb["id"]);
    assert_eq!(body["device"]["state"], "connected");
    assert!(
        sent(&commands)
            .iter()
            .any(|c| c["command"] == "interview_node" && c["args"]["node_id"] == 9)
    );
}

async fn wait_for_switch_count(
    commands: &Arc<Mutex<Vec<Value>>>,
    node: u64,
    command: &str,
    expected: usize,
) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let count = switches(commands)
            .iter()
            .filter(|s| **s == (json!(node), json!(1), json!(command)))
            .count();
        if count >= expected {
            return;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for {expected} {command} commands on node {node} (got {count})"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test]
async fn unanswered_label_and_scene_off_retries_until_answered_and_stops_when_turned_on() {
    // Part A: direct label off retries only the unanswered light and stops once it answers.
    let fake = Fake {
        silent_for: vec![((5, 1), 2)],
        ..Fake::default()
    };
    let (addr, commands, _) = fake_light_server(plug_nodes(), fake).await;
    let (db, sql) = ledger();
    let home = home_link::Home::new(db, Some(format!("ws://{addr}/ws")))
        .with_schedule_retry(Duration::from_millis(100));
    let app = home.router();
    let room = create_label(&app, json!({ "name": "room" })).await;
    for (vendor, serial) in [("Tapo", TAPO), ("Plugco", "plug-a")] {
        let device = add_device(
            &app,
            &sql,
            json!({ "vendor": vendor, "serial_number": serial }),
        )
        .await;
        assert_eq!(assign(&app, &device, &[&room]).await.0, StatusCode::OK);
    }
    let (status, body) = call(
        &app,
        "POST",
        &format!("/api/labels/{}/off", room["id"]),
        None,
    )
    .await;
    assert_eq!(
        (status, &body["switched"], &body["no_response"]),
        (StatusCode::OK, &json!(1), &json!(1)),
        "{body}"
    );
    wait_for_switch_count(&commands, 5, "Off", 3).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    let offs = |node: u64| {
        switches(&commands)
            .iter()
            .filter(|s| **s == (json!(node), json!(1), json!("Off")))
            .count()
    };
    assert_eq!(
        (offs(5), offs(20)),
        (3, 1),
        "unanswered light retried once and stopped; answered plug not sent again"
    );

    // Part B: scene off on a single-light label cancelled when the same label is turned ON.
    let fake = Fake {
        silent_for: vec![((5, 1), 2)],
        ..Fake::default()
    };
    let (addr, commands, _) = fake_light_server(plug_nodes(), fake).await;
    let (db, sql) = ledger();
    let home = home_link::Home::new(db, Some(format!("ws://{addr}/ws")))
        .with_config(config_from_yaml("scenes:\n  おやすみ:\n    - off: room\n"))
        .with_schedule_retry(Duration::from_millis(300));
    let app = home.router();
    let room = create_label(&app, json!({ "name": "room" })).await;
    let tapo = add_device(
        &app,
        &sql,
        json!({ "vendor": "Tapo", "serial_number": TAPO }),
    )
    .await;
    assert_eq!(assign(&app, &tapo, &[&room]).await.0, StatusCode::OK);
    sql.execute(
        "UPDATE labels SET \"on\" = 1 WHERE id = ?1",
        [room["id"].as_i64().unwrap()],
    )
    .unwrap();

    let (status, _) = call(&app, "POST", "/api/scenes/おやすみ/run", None).await;
    assert_eq!(status, StatusCode::OK, "scene ran");
    // Immediately turn the same label ON before the off retry fires.
    let (status, body) = call(
        &app,
        "POST",
        &format!("/api/labels/{}/on", room["id"]),
        None,
    )
    .await;
    assert_eq!(
        (status, &body["switched"]),
        (StatusCode::OK, &json!(1)),
        "{body}"
    );
    tokio::time::sleep(Duration::from_millis(750)).await;
    let count = |cmd: &str| {
        switches(&commands)
            .iter()
            .filter(|s| **s == (json!(5), json!(1), json!(cmd)))
            .count()
    };
    assert_eq!(
        (count("Off"), count("On")),
        (2, 1),
        "no Off retry sent after the label was turned ON"
    );
    assert_eq!(
        label_states(&app).await,
        [(json!("room"), json!(true))],
        "label stays ON"
    );
}

#[tokio::test]
async fn unanswered_label_on_retries_until_answered() {
    let fake = Fake {
        silent_for: vec![((5, 1), 2)],
        ..Fake::default()
    };
    let (addr, commands, _) = fake_light_server(plug_nodes(), fake).await;
    let (db, sql) = ledger();
    let home = home_link::Home::new(db, Some(format!("ws://{addr}/ws")))
        .with_schedule_retry(Duration::from_millis(100));
    let app = home.router();
    let room = create_label(&app, json!({ "name": "room" })).await;
    for (vendor, serial) in [("Tapo", TAPO), ("Plugco", "plug-a")] {
        let device = add_device(
            &app,
            &sql,
            json!({ "vendor": vendor, "serial_number": serial }),
        )
        .await;
        assert_eq!(assign(&app, &device, &[&room]).await.0, StatusCode::OK);
    }
    let (status, body) = call(
        &app,
        "POST",
        &format!("/api/labels/{}/on", room["id"]),
        None,
    )
    .await;
    assert_eq!(
        (status, &body["switched"], &body["no_response"]),
        (StatusCode::OK, &json!(1), &json!(1)),
        "{body}"
    );
    wait_for_switch_count(&commands, 5, "On", 3).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    let ons = |node: u64| {
        switches(&commands)
            .iter()
            .filter(|s| **s == (json!(node), json!(1), json!("On")))
            .count()
    };
    assert_eq!(
        (ons(5), ons(20)),
        (3, 1),
        "unanswered light retried once on ON and stopped"
    );
}

#[tokio::test]
async fn unanswered_label_on_retry_stops_when_turned_off() {
    let fake = Fake {
        silent_for: vec![((5, 1), 2)],
        ..Fake::default()
    };
    let (addr, commands, _) = fake_light_server(plug_nodes(), fake).await;
    let (db, sql) = ledger();
    let home = home_link::Home::new(db, Some(format!("ws://{addr}/ws")))
        .with_schedule_retry(Duration::from_millis(300));
    let app = home.router();
    let room = create_label(&app, json!({ "name": "room" })).await;
    let tapo = add_device(
        &app,
        &sql,
        json!({ "vendor": "Tapo", "serial_number": TAPO }),
    )
    .await;
    assert_eq!(assign(&app, &tapo, &[&room]).await.0, StatusCode::OK);
    sql.execute(
        "UPDATE labels SET \"on\" = 0 WHERE id = ?1",
        [room["id"].as_i64().unwrap()],
    )
    .unwrap();

    let (status, body) = call(
        &app,
        "POST",
        &format!("/api/labels/{}/on", room["id"]),
        None,
    )
    .await;
    assert_eq!(
        (status, &body["no_response"]),
        (StatusCode::OK, &json!(1)),
        "{body}"
    );
    let (status, body) = call(
        &app,
        "POST",
        &format!("/api/labels/{}/off", room["id"]),
        None,
    )
    .await;
    assert_eq!(
        (status, &body["switched"]),
        (StatusCode::OK, &json!(1)),
        "{body}"
    );
    tokio::time::sleep(Duration::from_millis(750)).await;
    let count = |cmd: &str| {
        switches(&commands)
            .iter()
            .filter(|s| **s == (json!(5), json!(1), json!(cmd)))
            .count()
    };
    assert_eq!(
        (count("On"), count("Off")),
        (2, 1),
        "no On retry sent after the label was turned OFF"
    );
    assert_eq!(
        label_states(&app).await,
        [(json!("room"), json!(false))],
        "label stays OFF"
    );
}

#[tokio::test]
async fn unanswered_override_release_retries_as_release_not_toggle() {
    let fake = Fake {
        silent_for: vec![((5, 1), 2)],
        ..Fake::default()
    };
    let (addr, commands, _) = fake_light_server(plug_nodes(), fake).await;
    let (db, sql) = ledger();
    let home = home_link::Home::new(db, Some(format!("ws://{addr}/ws")))
        .with_schedule_retry(Duration::from_millis(100));
    let app = home.router();
    let game = create_label(
        &app,
        json!({ "name": "game", "override_level": 200, "override_kelvin": 5000 }),
    )
    .await;
    for (vendor, serial) in [("Tapo", TAPO), ("Plugco", "plug-a")] {
        let device = add_device(
            &app,
            &sql,
            json!({ "vendor": vendor, "serial_number": serial }),
        )
        .await;
        assert_eq!(assign(&app, &device, &[&game]).await.0, StatusCode::OK);
    }
    sql.execute(
        "UPDATE labels SET \"on\" = 1 WHERE id = ?1",
        [game["id"].as_i64().unwrap()],
    )
    .unwrap();

    let (status, body) = call(
        &app,
        "POST",
        &format!("/api/labels/{}/toggle", game["id"]),
        None,
    )
    .await;
    assert_eq!(
        (
            status,
            &body["action"],
            &body["switched"],
            &body["no_response"]
        ),
        (StatusCode::OK, &json!("release"), &json!(1), &json!(1)),
        "{body}"
    );
    wait_for_switch_count(&commands, 5, "Off", 3).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    let count = |node: u64, cmd: &str| {
        switches(&commands)
            .iter()
            .filter(|s| **s == (json!(node), json!(1), json!(cmd)))
            .count()
    };
    assert_eq!(
        (count(5, "Off"), count(5, "On"), count(20, "Off")),
        (3, 0, 1),
        "release retry sends Off to the missed light, never toggling back On"
    );
}
