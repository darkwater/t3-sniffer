//! BLE peripheral: advertises as `t3-sniffer` with one service, takes command lines on
//! `command` and streams [`link`](crate::link) messages as notifications on `events`.
//!
//! One client at a time; no pairing. Advertising restarts when the client goes away.

#![allow(
    clippy::large_stack_frames,
    reason = "the BLE host's resources and the GATT tables are big; they live in the task's \
    static future, and trouble-host's macros generate the rest"
)]

use core::sync::atomic::Ordering;

use embassy_futures::select::select;
use esp_hal::peripherals::BT;
use esp_radio::ble::controller::BleConnector;
use log::{info, warn};
use trouble_host::prelude::*;

use crate::link;

const NAME: &str = "t3-sniffer";
/// The service UUID (also in the web page) in advertising order (little-endian).
const SERVICE_UUID_LE: [u8; 16] = [
    0x3e, 0xac, 0x9f, 0x46, 0x44, 0x2c, 0xaf, 0xa1, 0x38, 0x40, 0xf4, 0x1a, 0x9b, 0xce, 0x23, 0xa5,
];

const CONNECTIONS_MAX: usize = 1;
/// Signal + ATT.
const L2CAP_CHANNELS_MAX: usize = 2;
/// Largest notification payload we build; the negotiated MTU usually allows less.
const CHUNK_MAX: usize = 244;

#[gatt_server]
struct Server {
    sniffer: SnifferService,
}

#[gatt_service(uuid = "a523ce9b-1af4-4038-a1af-2c44469fac3e")]
struct SnifferService {
    /// A command line, as typed on the serial console.
    #[characteristic(uuid = "a523ce9b-1af4-4038-a1af-2c44469fac3f", write, write_without_response)]
    command: heapless::Vec<u8, 64>,
    /// The message stream, see [`link`](crate::link).
    #[characteristic(uuid = "a523ce9b-1af4-4038-a1af-2c44469fac40", notify)]
    events: heapless::Vec<u8, CHUNK_MAX>,
}

#[embassy_executor::task]
pub async fn run(bt: BT<'static>) {
    let connector = BleConnector::new(bt, Default::default()).expect("BLE init");
    let controller: ExternalController<_, 20> = ExternalController::new(connector);

    // A static random address from the chip's MAC, so the phone sees the same device each boot.
    let mac = esp_hal::efuse::base_mac_address();
    let mut addr = [0u8; 6];
    addr.copy_from_slice(mac.as_bytes());
    addr.reverse();
    addr[5] |= 0xc0;
    let address = Address::random(addr);
    info!("BLE address {address:?}");

    let mut resources: HostResources<_, DefaultPacketPool, CONNECTIONS_MAX, L2CAP_CHANNELS_MAX> =
        HostResources::new();
    let stack = trouble_host::new(controller, &mut resources)
        .set_random_address(address)
        .build();
    let mut runner = stack.runner();
    let mut peripheral = stack.peripheral();
    let server = Server::new_with_config(GapConfig::Peripheral(PeripheralConfig {
        name: NAME,
        appearance: &appearance::UNKNOWN,
    }))
    .expect("GATT server");

    let host = async {
        loop {
            if let Err(e) = runner.run().await {
                panic!("BLE host: {e:?}");
            }
        }
    };
    let app = async {
        loop {
            let conn = match advertise(&mut peripheral, &server).await {
                Ok(conn) => conn,
                Err(e) => panic!("BLE advertise: {e:?}"),
            };
            info!("BLE connected");
            select(events(&server, &conn), stream(&server, &conn)).await;
            link::CONNECTED.store(false, Ordering::Relaxed);
            link::OUT.clear();
            info!("BLE disconnected");
        }
    };
    select(host, app).await;
}

async fn advertise<'values, 'server, C: Controller>(
    peripheral: &mut Peripheral<'values, C, DefaultPacketPool>,
    server: &'server Server<'values>,
) -> Result<GattConnection<'values, 'server, DefaultPacketPool>, BleHostError<C::Error>> {
    let mut adv_data = [0; 31];
    let adv_len = AdStructure::encode_slice(
        &[
            AdStructure::Flags(LE_GENERAL_DISCOVERABLE | BR_EDR_NOT_SUPPORTED),
            AdStructure::IncompleteServiceUuids128(&[SERVICE_UUID_LE]),
        ],
        &mut adv_data[..],
    )?;
    let mut scan_data = [0; 31];
    let scan_len = AdStructure::encode_slice(
        &[AdStructure::CompleteLocalName(NAME.as_bytes())],
        &mut scan_data[..],
    )?;
    let advertiser = peripheral
        .advertise(&Default::default(), Advertisement::ConnectableScannableUndirected {
            adv_data: &adv_data[..adv_len],
            scan_data: &scan_data[..scan_len],
        })
        .await?;
    info!("BLE advertising");
    let conn = advertiser.accept().await?.with_attribute_server(server)?;
    Ok(conn)
}

/// Handles reads, writes and subscriptions until the client disconnects.
async fn events<P: PacketPool>(server: &Server<'_>, conn: &GattConnection<'_, '_, P>) {
    let command = server.sniffer.command.handle;
    let events = &server.sniffer.events;
    loop {
        match conn.next().await {
            GattConnectionEvent::Disconnected { reason } => {
                info!("BLE disconnect reason {reason:?}");
                return;
            }
            GattConnectionEvent::Gatt { event } => {
                if let GattEvent::Write(write) = &event
                    && write.handle() == command
                {
                    let line = write.with_data(|_, data| {
                        let line = core::str::from_utf8(data).unwrap_or("").trim();
                        heapless::String::try_from(line).ok()
                    });
                    if let Some(line) = line {
                        info!("BLE command: {line}");
                        let _ = link::COMMANDS.try_send(line);
                    }
                }
                let subscribed_before = events.should_notify(conn);
                match event.accept() {
                    Ok(reply) => reply.send().await,
                    Err(e) => warn!("BLE reply: {e:?}"),
                }
                // A CCCD write: the client (un)subscribed to the stream.
                let subscribed = events.should_notify(conn);
                if subscribed != subscribed_before {
                    link::OUT.clear();
                    link::CONNECTED.store(subscribed, Ordering::Relaxed);
                    if subscribed {
                        info!("BLE client subscribed, MTU {}", conn.raw().att_mtu());
                        let _ = link::OUT.try_send(link::version_message());
                        if let Some(mode) = link::CURRENT_MODE.lock().await.clone() {
                            let _ = link::OUT.try_send(mode);
                        }
                        let mut status = crate::record::status_message();
                        link::finish(&mut status);
                        let _ = link::OUT.try_send(status);
                    }
                }
            }
            _ => {}
        }
    }
}

/// Sends queued messages, each split into notifications that fit the MTU.
async fn stream<P: PacketPool>(server: &Server<'_>, conn: &GattConnection<'_, '_, P>) {
    let events = &server.sniffer.events;
    loop {
        let msg = link::OUT.receive().await;
        let chunk = (conn.raw().att_mtu() as usize)
            .saturating_sub(3)
            .clamp(20, CHUNK_MAX);
        for part in msg.chunks(chunk) {
            if let Err(e) = events.notify_raw(conn, part, false).await {
                warn!("BLE notify: {e:?}");
                return;
            }
        }
    }
}
