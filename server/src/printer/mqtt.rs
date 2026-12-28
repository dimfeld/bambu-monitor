use std::{sync::Arc, time::Duration};

use rumqttc::{
    AsyncClient, ConnectReturnCode, ConnectionError, Event, MqttOptions, Packet, QoS,
    SubscribeReasonCode, TlsConfiguration, Transport,
};
use tokio::{
    sync::mpsc,
    time::{Instant, sleep, timeout_at},
};
use tracing::{info, warn};
use uuid::Uuid;

use super::{
    Input,
    protocol::{MAX_REPORT, Report, ReportError},
    retry_delay, tls,
};
use crate::{config::PrinterAccess, state::Connection};

const PUSH_ALL: &[u8] = br#"{"pushing":{"sequence_id":"0","command":"pushall"}}"#;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

pub async fn supervise(access: Arc<PrinterAccess>, tx: mpsc::Sender<Input>) {
    let mut failures = 0;
    loop {
        if tx
            .send(Input::Connection(Connection::Connecting))
            .await
            .is_err()
        {
            return;
        }
        let reason = session(&access, 8883, &tx, &mut failures).await;
        if tx.send(Input::Connection(reason)).await.is_err() {
            return;
        }
        let delay = retry_delay(failures);
        warn!(
            ?reason,
            retry_ms = delay.as_millis(),
            "Printer status interrupted"
        );
        failures = failures.saturating_add(1);
        sleep(delay).await;
    }
}

async fn session(
    access: &PrinterAccess,
    port: u16,
    tx: &mpsc::Sender<Input>,
    failures: &mut u32,
) -> Connection {
    let printer = &access.printer;
    let mut options = MqttOptions::new(
        format!("bm-{}", &Uuid::new_v4().simple().to_string()[..16]),
        &printer.host,
        port,
    );
    options
        .set_credentials("bblp", &access.code)
        .set_keep_alive(Duration::from_secs(20))
        .set_max_packet_size(MAX_REPORT + 512, 4096)
        .set_transport(Transport::Tls(TlsConfiguration::Rustls(tls::pinned(
            access.mqtt_pin,
        ))));
    let (client, mut event_loop) = AsyncClient::new(options, 8);
    event_loop
        .network_options
        .set_connection_timeout(CONNECT_TIMEOUT.as_secs());
    let topic = format!("device/{}/report", printer.serial);
    let request = format!("device/{}/request", printer.serial);
    let stale = Duration::from_secs(printer.stale_seconds);
    let mut deadline = Instant::now() + CONNECT_TIMEOUT;
    let mut subscribed = false;
    let mut received = false;
    loop {
        let event = match timeout_at(deadline, event_loop.poll()).await {
            Err(_) if subscribed => return Connection::Stale,
            Err(_) => return Connection::Disconnected,
            Ok(Err(ConnectionError::ConnectionRefused(
                ConnectReturnCode::BadUserNamePassword | ConnectReturnCode::NotAuthorized,
            ))) => return Connection::AuthenticationFailed,
            Ok(Err(ConnectionError::Tls(error))) => {
                warn!(%error, "Printer TLS handshake failed. Check the certificate fingerprint");
                return Connection::Disconnected;
            }
            Ok(Err(_)) => {
                // rumqttc can decode reports and then see EOF in the same read.
                // Preserve a final job update before replacing the event loop.
                for event in event_loop.state.events.drain(..) {
                    if let Event::Incoming(Packet::Publish(message)) = event
                        && message.topic == topic
                        && let Ok(report) = Report::parse(&message.payload)
                    {
                        let _ = tx.send(Input::Report(report)).await;
                    }
                }
                return Connection::Disconnected;
            }
            Ok(Ok(event)) => event,
        };
        let Event::Incoming(packet) = event else {
            continue;
        };
        match packet {
            Packet::ConnAck(_) => {
                if client.try_subscribe(&topic, QoS::AtMostOnce).is_err() {
                    return Connection::Disconnected;
                }
            }
            Packet::SubAck(ack) if !subscribed => {
                if !matches!(
                    ack.return_codes.as_slice(),
                    [SubscribeReasonCode::Success(_)]
                ) {
                    return Connection::AuthenticationFailed;
                }
                subscribed = true;
                deadline = Instant::now() + stale;
                if client
                    .try_publish(&request, QoS::AtMostOnce, false, PUSH_ALL)
                    .is_err()
                {
                    return Connection::Disconnected;
                }
            }
            Packet::Publish(message) if message.topic == topic => {
                match Report::parse(&message.payload) {
                    Ok(report) => {
                        if !received {
                            info!("Receiving printer reports");
                            received = true;
                        }
                        *failures = 0;
                        deadline = Instant::now() + stale;
                        if tx.send(Input::Report(report)).await.is_err() {
                            return Connection::Disconnected;
                        }
                    }
                    Err(ReportError::Unrelated) => {}
                    Err(error) => warn!(%error, "Ignored printer report"),
                }
            }
            Packet::Disconnect => return Connection::Disconnected,
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use bytes::BytesMut;
    use rumqttc::Publish;
    use rustls::{ServerConfig, pki_types::PrivatePkcs8KeyDer};
    use sha2::{Digest, Sha256};
    use tokio::{
        io::{AsyncRead, AsyncReadExt, AsyncWriteExt},
        net::TcpListener,
    };
    use tokio_rustls::TlsAcceptor;

    use super::*;

    async fn packet(stream: &mut (impl AsyncRead + Unpin)) -> Packet {
        let mut buffer = BytesMut::new();
        loop {
            if let Ok(packet) = Packet::read(&mut buffer, MAX_REPORT) {
                return packet;
            }
            assert!(buffer.len() < 4096);
            buffer.extend_from_slice(&[stream.read_u8().await.unwrap()]);
        }
    }

    #[tokio::test]
    async fn authenticates_subscribes_requests_a_report_and_handles_stalls() {
        let cert = rcgen::generate_simple_self_signed(vec!["printer.local".into()]).unwrap();
        let pin: [u8; 32] = Sha256::digest(cert.cert.der()).into();
        let key = PrivatePkcs8KeyDer::from(cert.signing_key.serialize_der());
        let server = ServerConfig::builder_with_provider(Arc::new(
            rustls::crypto::aws_lc_rs::default_provider(),
        ))
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(vec![cert.cert.der().clone()], key.into())
        .unwrap();
        let acceptor = TlsAcceptor::from(Arc::new(server));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let access = PrinterAccess {
            printer: toml::from_str(
                "name='A1'\nhost='127.0.0.1'\nserial='A1'\ntls_sha256=''\nstale_seconds=1",
            )
            .unwrap(),
            code: "synthetic".into(),
            mqtt_pin: pin,
            camera_pin: pin,
        };
        let (tx, mut rx) = mpsc::channel(8);
        let mut failures = 1;
        for result in [
            Connection::AuthenticationFailed,
            Connection::Stale,
            Connection::Disconnected,
        ] {
            let broker = async {
                let (stream, _) = listener.accept().await.unwrap();
                let mut stream = acceptor.accept(stream).await.unwrap();
                let Packet::Connect(connect) = packet(&mut stream).await else {
                    panic!()
                };
                let login = connect.login.unwrap();
                assert_eq!(login.username, "bblp");
                assert_eq!(login.password, access.code);
                if result == Connection::AuthenticationFailed {
                    stream.write_all(&[0x20, 2, 0, 5]).await.unwrap();
                    stream.flush().await.unwrap();
                    return;
                }
                stream.write_all(&[0x20, 2, 0, 0]).await.unwrap();
                let Packet::Subscribe(sub) = packet(&mut stream).await else {
                    panic!()
                };
                assert_eq!(sub.filters.len(), 1);
                assert_eq!(sub.filters[0].path, "device/A1/report");
                let [high, low] = sub.pkid.to_be_bytes();
                stream.write_all(&[0x90, 3, high, low, 0]).await.unwrap();
                let Packet::Publish(request) = packet(&mut stream).await else {
                    panic!()
                };
                assert_eq!(request.topic, "device/A1/request");
                assert_eq!(&request.payload[..], PUSH_ALL);
                let mut data = BytesMut::new();
                for payload in ["{oops", include_str!("../../tests/fixtures/active.json")] {
                    Publish::new("device/A1/report", QoS::AtMostOnce, payload)
                        .write(&mut data)
                        .unwrap();
                }
                stream.write_all(&data).await.unwrap();
                stream.flush().await.unwrap();
                if result == Connection::Stale {
                    // No more status messages. The client must close the connection.
                    let _ = stream.read_u8().await;
                }
            };
            let (reason, _) = tokio::time::timeout(Duration::from_secs(5), async {
                tokio::join!(session(&access, port, &tx, &mut failures), broker)
            })
            .await
            .unwrap();
            assert_eq!(reason, result);
            if result != Connection::AuthenticationFailed {
                assert!(matches!(rx.try_recv(), Ok(Input::Report(_))));
                assert_eq!(failures, 0);
            }
            assert!(rx.try_recv().is_err());
        }
    }
}
