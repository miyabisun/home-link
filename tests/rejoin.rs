#![cfg(unix)]
#![cfg(test)]

//! End-to-end verification of Bluetooth adapter selection by MAC address and auto-rejoining a
//! `down` (unavailable) ledger light that advertises for Matter commissioning, against a private
//! `dbus-daemon` serving a mock `org.bluez` and a fake `matterjs-server` (`/ws` and `/ble`).

#[path = "support/scratch.rs"]
mod scratch;

use std::{
    collections::HashMap,
    net::SocketAddr,
    path::Path,
    process::{Child, Command, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use axum::{
    Router,
    extract::{
        State,
        ws::{Message, WebSocket, WebSocketUpgrade},
    },
    response::IntoResponse,
    routing::get,
};
use scratch::Scratch;
use serde_json::{Value, json};
use tokio::net::TcpListener;
use zbus::{Connection, fdo::ObjectManager, interface, zvariant::OwnedValue};

/// Spec example QR code: discriminator 3840 (0x0F00), vendor 0xFFF1, product 0x8000.
const QR_KITCHEN_1: &str = "MT:Y.K9042C00KA0648G00";
/// Valid manual code with a different short discriminator (4), so it never matches `QR_KITCHEN_1`.
const MANUAL_KITCHEN_2: &str = "10482735974";
/// Matter BLE commissioning service UUID (0xFFF6).
const MATTER_SERVICE: &str = "0000fff6-0000-1000-8000-00805f9b34fb";

struct ChildGuard(Child);

impl Drop for ChildGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

struct MockAdapter {
    address: String,
    powered: bool,
    started_discovery: Arc<AtomicBool>,
    discovering: AtomicBool,
}

#[interface(name = "org.bluez.Adapter1")]
impl MockAdapter {
    #[zbus(property)]
    fn address(&self) -> &str {
        &self.address
    }

    #[zbus(property)]
    fn powered(&self) -> bool {
        self.powered
    }

    #[zbus(property)]
    fn discovering(&self) -> bool {
        self.discovering.load(Ordering::SeqCst)
    }

    fn set_discovery_filter(&self, filter: HashMap<String, OwnedValue>) {
        let _ = (self.powered, filter);
    }

    fn start_discovery(&self) {
        self.started_discovery.store(true, Ordering::SeqCst);
        self.discovering.store(true, Ordering::SeqCst);
    }

    fn stop_discovery(&self) {
        self.discovering.store(false, Ordering::SeqCst);
    }
}

struct MockDevice {
    address: String,
    rssi: i16,
    service_data: HashMap<String, Vec<u8>>,
    uuids: Vec<String>,
}

#[interface(name = "org.bluez.Device1")]
impl MockDevice {
    #[zbus(property)]
    fn address(&self) -> &str {
        &self.address
    }

    #[zbus(property, name = "RSSI")]
    fn rssi(&self) -> i16 {
        self.rssi
    }

    #[zbus(property)]
    fn service_data(&self) -> HashMap<String, OwnedValue> {
        self.service_data
            .iter()
            .map(|(uuid, bytes)| {
                (
                    uuid.clone(),
                    OwnedValue::try_from(zbus::zvariant::Value::from(bytes.clone()))
                        .expect("byte array value"),
                )
            })
            .collect()
    }

    #[zbus(property, name = "UUIDs")]
    fn uuids(&self) -> Vec<String> {
        self.uuids.clone()
    }
}

#[derive(Default)]
struct FakeMatter {
    proxy_greeted: bool,
    commissioned_codes: Vec<String>,
    removed_nodes: Vec<u64>,
    commissioned: bool,
}

fn bulb_node(node_id: u64, serial: &str, available: bool) -> Value {
    json!({
        "node_id": node_id,
        "available": available,
        "attributes": {
            "0/40/1": "Repro",
            "0/40/15": serial,
            "0/40/3": "Bulb",
            "0/49/65532": 2,
            "1/29/0": [{ "0": 269, "1": 1 }],
            "1/6/0": available,
        }
    })
}

fn matter_nodes(state: &FakeMatter) -> Value {
    let mut nodes = vec![bulb_node(30, "kitchen-2", false)];
    if !state.removed_nodes.contains(&29) {
        nodes.push(bulb_node(29, "kitchen-1", false));
    }
    if state.commissioned {
        nodes.push(bulb_node(31, "kitchen-1", true));
    }
    Value::Array(nodes)
}

async fn handle_ble(
    ws: WebSocketUpgrade,
    State(state): State<Arc<Mutex<FakeMatter>>>,
) -> impl IntoResponse {
    ws.on_upgrade(move |mut socket: WebSocket| async move {
        while let Some(Ok(Message::Text(text))) = socket.recv().await {
            let Ok(msg) = serde_json::from_str::<Value>(&text) else {
                continue;
            };
            if msg["type"] == "hello" {
                state.lock().unwrap().proxy_greeted = true;
                let reply = json!({ "type": "hello_response", "version": 1 });
                if socket
                    .send(Message::Text(reply.to_string().into()))
                    .await
                    .is_err()
                {
                    return;
                }
            }
        }
    })
}

async fn handle_ws(
    ws: WebSocketUpgrade,
    State(state): State<Arc<Mutex<FakeMatter>>>,
) -> impl IntoResponse {
    ws.on_upgrade(move |mut socket: WebSocket| async move {
        let info = json!({
            "fabric_id": 1,
            "schema_version": 13,
            "bluetooth_enabled": true,
            "thread_credentials_set": true,
        });
        if socket
            .send(Message::Text(info.to_string().into()))
            .await
            .is_err()
        {
            return;
        }
        while let Some(Ok(Message::Text(text))) = socket.recv().await {
            let command: Value = serde_json::from_str(&text).unwrap();
            let id = command["message_id"].clone();
            let name = command["command"].as_str().unwrap_or_default().to_owned();
            let reply = reply_matter_command(&state, &id, &name, &command["args"]);
            if socket
                .send(Message::Text(reply.to_string().into()))
                .await
                .is_err()
            {
                return;
            }
            if name == "start_listening" {
                tokio::time::sleep(Duration::from_mins(1)).await;
                return;
            }
        }
    })
}

fn reply_matter_command(
    state: &Arc<Mutex<FakeMatter>>,
    id: &Value,
    name: &str,
    args: &Value,
) -> Value {
    let mut matter = state.lock().unwrap();
    match name {
        "get_nodes" | "start_listening" => {
            json!({ "message_id": id, "result": matter_nodes(&matter) })
        }
        "commission_with_code" => {
            let code = args["code"].as_str().unwrap_or_default().to_owned();
            matter.commissioned_codes.push(code);
            matter.commissioned = true;
            json!({ "message_id": id, "result": bulb_node(31, "kitchen-1", true) })
        }
        "remove_node" => {
            if let Some(node_id) = args["node_id"].as_u64() {
                matter.removed_nodes.push(node_id);
            }
            json!({ "message_id": id, "result": null })
        }
        "remove_wifi_credentials" | "interview_node" => {
            json!({ "message_id": id, "result": null })
        }
        "read_attribute" => json!({ "message_id": id, "result": { "1/6/0": true } }),
        other => panic!("unexpected matter command: {other}"),
    }
}

async fn start_fake_matter(state: Arc<Mutex<FakeMatter>>) -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app = Router::new()
        .route("/ws", get(handle_ws))
        .route("/ble", get(handle_ble))
        .with_state(state);
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    addr
}

fn start_private_dbus(scratch: &Scratch) -> (ChildGuard, String) {
    let sock = scratch.path().join("dbus.sock");
    let config = scratch.path().join("dbus.conf");
    let address = format!("unix:path={}", sock.display());
    std::fs::write(
        &config,
        format!(
            r#"<!DOCTYPE busconfig PUBLIC "-//freedesktop//DTD D-BUS Bus Configuration 1.0//EN"
 "http://www.freedesktop.org/standards/dbus/1.0/busconfig.dtd">
<busconfig>
  <type>session</type>
  <listen>{address}</listen>
  <auth>EXTERNAL</auth>
  <policy context="default">
    <allow send_destination="*" eavesdrop="true"/>
    <allow eavesdrop="true"/>
    <allow own="*"/>
  </policy>
</busconfig>
"#
        ),
    )
    .unwrap();
    let child = ChildGuard(
        Command::new("dbus-daemon")
            .arg(format!("--config-file={}", config.display()))
            .arg("--nofork")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("dbus-daemon must be available for mock BlueZ test"),
    );
    let deadline = Instant::now() + Duration::from_secs(5);
    while !sock.exists() {
        assert!(
            Instant::now() < deadline,
            "dbus-daemon socket did not appear"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    (child, address)
}

async fn serve_mock_bluez(
    dbus_addr: &str,
    ub500_started: Arc<AtomicBool>,
    ax200_started: Arc<AtomicBool>,
) -> Connection {
    zbus::connection::Builder::address(dbus_addr)
        .unwrap()
        .name("org.bluez")
        .unwrap()
        .serve_at("/", ObjectManager)
        .unwrap()
        .serve_at(
            "/org/bluez/hci0",
            MockAdapter {
                address: "AA:BB:CC:DD:EE:FF".into(),
                powered: true,
                started_discovery: ub500_started,
                discovering: AtomicBool::new(false),
            },
        )
        .unwrap()
        .serve_at(
            "/org/bluez/hci2",
            MockAdapter {
                address: "11:22:33:44:55:66".into(),
                powered: true,
                started_discovery: ax200_started,
                discovering: AtomicBool::new(false),
            },
        )
        .unwrap()
        .serve_at(
            "/org/bluez/hci2/dev_12_34_56_78_9A_BC",
            MockDevice {
                address: "12:34:56:78:9A:BC".into(),
                rssi: -58,
                // Opcode 0, discriminator 3840 (0x0F00 LE), VID 0xFFF1 LE, PID 0x8000 LE.
                service_data: HashMap::from([(
                    MATTER_SERVICE.into(),
                    vec![0x00, 0x00, 0x0F, 0xF1, 0xFF, 0x00, 0x80, 0x00],
                )]),
                uuids: Vec::new(),
            },
        )
        .unwrap()
        .build()
        .await
        .unwrap()
}

fn seed_down_lights(db_path: &Path) {
    let db = home_link::open_db(db_path.to_str().unwrap()).unwrap();
    let now_secs = i64::try_from(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs(),
    )
    .unwrap();
    db.execute(
        "INSERT INTO devices (id, vendor, serial_number, name, qr_payload)
         VALUES (1, 'Repro', 'kitchen-1', 'キッチン1', ?1),
                (2, 'Repro', 'kitchen-2', 'キッチン2', ?2)",
        rusqlite::params![QR_KITCHEN_1, MANUAL_KITCHEN_2],
    )
    .unwrap();
    db.execute(
        "INSERT INTO light_outages (key, node_id, endpoint, name, network, started_at, found_by, device_id)
         VALUES ('29/1', 29, 1, 'キッチン1', 'thread', ?1, 'unavailable', 1),
                ('30/1', 30, 1, 'キッチン2', 'thread', ?1, 'unavailable', 2)",
        rusqlite::params![now_secs - 600],
    )
    .unwrap();
}

async fn wait_for_rejoin(
    client: &reqwest::Client,
    port: u16,
    matter_state: &Arc<Mutex<FakeMatter>>,
) -> Value {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let matter_done = {
            let matter = matter_state.lock().unwrap();
            matter.proxy_greeted
                && matter.commissioned_codes == vec![QR_KITCHEN_1.to_owned()]
                && matter.removed_nodes == vec![29]
        };
        if matter_done
            && let Ok(resp) = client
                .get(format!("http://127.0.0.1:{port}/api/lights/watch"))
                .send()
                .await
            && let Ok(body) = resp.text().await
            && let Ok(watch) = serde_json::from_str::<Value>(&body)
            && watch["lights"].as_array().is_some_and(|lights| {
                lights.iter().any(|light| {
                    light["device_id"] == 1
                        && ((light["state"] == "connected" && light["node_id"] == 31)
                            || (light["outage"]["rejoin"]["rejoined"] == true
                                && light["outage"]["rejoin"]["attempts"] == 1))
                })
            })
        {
            return watch;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for down light to be recommissioned: {:?}",
            (
                matter_state.lock().unwrap().proxy_greeted,
                matter_state.lock().unwrap().commissioned_codes.clone(),
                matter_state.lock().unwrap().removed_nodes.clone(),
            )
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn down_light_advertising_commissioning_is_rejoined_over_selected_adapter() {
    let scratch = Scratch::new("rejoin-down");
    let (_dbus, dbus_addr) = start_private_dbus(&scratch);

    let ub500_started = Arc::new(AtomicBool::new(false));
    let ax200_started = Arc::new(AtomicBool::new(false));
    let bluez = serve_mock_bluez(&dbus_addr, ub500_started.clone(), ax200_started.clone()).await;

    let matter_state = Arc::new(Mutex::new(FakeMatter::default()));
    let matter_addr = start_fake_matter(matter_state.clone()).await;

    let db_path = scratch.path().join("home-link.db");
    seed_down_lights(&db_path);

    let port_guard = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = port_guard.local_addr().unwrap().port();
    drop(port_guard);

    let _server = ChildGuard(
        Command::new(env!("CARGO_BIN_EXE_home-link"))
            .env("PORT", port.to_string())
            .env("DATABASE_PATH", &db_path)
            .env("LOG_LEVEL", "info")
            .env("MATTER_SERVER_URL", format!("ws://{matter_addr}/ws"))
            .env("BLUETOOTH_ADAPTER", "11:22:33:44:55:66")
            .env("DBUS_SYSTEM_BUS_ADDRESS", &dbus_addr)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );

    let client = reqwest::Client::new();
    let watch = wait_for_rejoin(&client, port, &matter_state).await;

    assert!(
        ax200_started.load(Ordering::SeqCst),
        "selected adapter hci2 (11:22:33:44:55:66) must be opened"
    );
    assert!(
        !ub500_started.load(Ordering::SeqCst),
        "unselected adapter hci0 (AA:BB:CC:DD:EE:FF) must never be touched"
    );

    let lights = watch["lights"].as_array().unwrap();
    let k2 = lights
        .iter()
        .find(|light| light["device_id"] == 2)
        .expect("kitchen-2 watched");
    assert_eq!(
        k2["outage"]["rejoin"]["reason"],
        Value::Null,
        "silent down light must not get no_advert: {k2}"
    );

    let attention_body = client
        .get(format!("http://127.0.0.1:{port}/api/attention"))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    let attention: Value = serde_json::from_str(&attention_body).unwrap();
    assert_eq!(
        attention["items"],
        json!([]),
        "silent down light must not emit any attention alert: {attention}"
    );

    drop(bluez);
}
