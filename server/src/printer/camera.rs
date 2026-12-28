//! A single idle timer and one upstream camera for every viewer.
use std::{io, sync::Arc, time::Duration};

use bytes::Bytes;
use rustls::pki_types::ServerName;
use thiserror::Error;
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    sync::{mpsc, watch},
    time::{Instant, sleep, timeout},
};
use tokio_rustls::TlsConnector;
use tracing::warn;
use zune_jpeg::{JpegDecoder, zune_core::bytestream::ZCursor};

use super::{Input, retry_delay, tls};
use crate::config::PrinterAccess;

const MAX_JPEG: usize = 2 * 1024 * 1024;
const MAX_VIEWERS: usize = 16;
const FRAME_TIMEOUT: Duration = Duration::from_secs(12);
const SAMPLE: &[u8] = include_bytes!("../../assets/planter.jpg");

#[derive(Debug, Error)]
enum CameraError {
    #[error("invalid frame size")]
    Size,
    #[error("invalid JPEG")]
    Invalid,
    #[error("camera connection interrupted")]
    Io(#[from] io::Error),
    #[error("camera timeout")]
    Timeout(#[from] tokio::time::error::Elapsed),
    #[error("invalid camera host")]
    Host,
}

fn authentication(code: &str) -> [u8; 80] {
    let mut data = [0; 80];
    data[..4].copy_from_slice(&64u32.to_le_bytes());
    data[4..8].copy_from_slice(&0x3000u32.to_le_bytes());
    data[16..20].copy_from_slice(b"bblp");
    // The configuration loader limits the code to 32 ASCII bytes.
    for (out, byte) in data[48..].iter_mut().zip(code.bytes()) {
        *out = byte
    }
    data
}

async fn read_frame(reader: &mut (impl AsyncRead + Unpin)) -> Result<Bytes, CameraError> {
    let mut header = [0; 16];
    reader.read_exact(&mut header).await?;
    let len = u32::from_le_bytes(header[..4].try_into().unwrap()) as usize;
    if !(4..=MAX_JPEG).contains(&len) {
        return Err(CameraError::Size);
    }
    let mut jpeg = vec![0; len];
    reader.read_exact(&mut jpeg).await?;
    if !jpeg.starts_with(&[0xff, 0xd8, 0xff]) || !jpeg.ends_with(&[0xff, 0xd9]) {
        return Err(CameraError::Invalid);
    }
    let mut decoder = JpegDecoder::new(ZCursor::new(jpeg.as_slice()));
    decoder.decode_headers().map_err(|_| CameraError::Invalid)?;
    let info = decoder.info().ok_or(CameraError::Invalid)?;
    if !(1..=4096).contains(&info.width) || !(1..=4096).contains(&info.height) {
        return Err(CameraError::Size);
    }
    Ok(jpeg.into())
}

#[derive(Clone)]
struct Frame {
    jpeg: Bytes,
    at: Instant,
}

#[derive(Clone)]
pub struct Camera {
    viewers: watch::Sender<usize>,
    frames: watch::Receiver<Option<Frame>>,
}

pub struct Viewer {
    camera: Camera,
}

impl Drop for Viewer {
    fn drop(&mut self) {
        self.camera.viewers.send_modify(|count| *count -= 1);
    }
}

impl Viewer {
    pub async fn next_frame(&mut self) -> Option<Bytes> {
        loop {
            self.camera.frames.changed().await.ok()?;
            if let Some(frame) = self.camera.frames.borrow_and_update().as_ref()
                && frame.at.elapsed() < FRAME_TIMEOUT
            {
                return Some(frame.jpeg.clone());
            }
        }
    }
}

impl Camera {
    pub fn subscribe(&self) -> Option<Viewer> {
        let accepted = self.viewers.send_if_modified(|count| {
            if *count >= MAX_VIEWERS {
                return false;
            }
            *count += 1;
            true
        });
        accepted.then(|| {
            let mut camera = self.clone();
            camera.frames.mark_changed();
            Viewer { camera }
        })
    }
}

pub struct Supervisor {
    viewers: watch::Receiver<usize>,
    frames: watch::Sender<Option<Frame>>,
    tx: mpsc::Sender<Input>,
    idle: Duration,
}

pub fn channel(tx: mpsc::Sender<Input>, idle: Duration) -> (Camera, Supervisor) {
    let (viewers, demand) = watch::channel(0);
    let (frames, latest) = watch::channel(None);
    (
        Camera {
            viewers,
            frames: latest,
        },
        Supervisor {
            viewers: demand,
            frames,
            tx,
            idle,
        },
    )
}

impl Supervisor {
    pub async fn run(mut self, access: Option<Arc<PrinterAccess>>) {
        while self.viewers.wait_for(|&n| n > 0).await.is_ok() {
            let mut demand = self.viewers.clone();
            let idle = async {
                while demand.wait_for(|&n| n == 0).await.is_ok() {
                    if !matches!(
                        timeout(self.idle, demand.wait_for(|&n| n > 0)).await,
                        Ok(Ok(_))
                    ) {
                        break;
                    }
                }
            };
            tokio::select! {
                _ = idle => {}
                _ = self.stream(access.as_deref()) => {}
            }
            self.frames.send_replace(None);
        }
    }

    fn publish(&self, jpeg: Bytes) {
        self.frames.send_replace(Some(Frame {
            jpeg,
            at: Instant::now(),
        }));
    }

    async fn stream(&self, access: Option<&PrinterAccess>) {
        let Some(access) = access else {
            loop {
                self.publish(Bytes::from_static(SAMPLE));
                sleep(Duration::from_secs(1)).await;
            }
        };
        let mut failures = 0;
        loop {
            let result = self.session(access, &mut failures).await;
            if let Err(error) = result {
                warn!(%error, "Camera unavailable");
                let _ = self.tx.send(Input::Camera(false)).await;
            }
            sleep(retry_delay(failures)).await;
            failures = failures.saturating_add(1);
        }
    }

    async fn session(&self, access: &PrinterAccess, failures: &mut u32) -> Result<(), CameraError> {
        let host = &access.printer.host;
        let name = ServerName::try_from(host.clone()).map_err(|_| CameraError::Host)?;
        let mut stream = timeout(Duration::from_secs(5), async {
            let tcp = TcpStream::connect((host.as_str(), 6000)).await?;
            let mut stream = TlsConnector::from(tls::pinned(access.camera_pin))
                .connect(name, tcp)
                .await?;
            stream.write_all(&authentication(&access.code)).await?;
            stream.flush().await?;
            Ok::<_, io::Error>(stream)
        })
        .await??;
        let mut first = true;
        loop {
            let jpeg = timeout(FRAME_TIMEOUT, read_frame(&mut stream)).await??;
            self.publish(jpeg);
            *failures = 0;
            if first {
                let _ = self.tx.send(Input::Camera(true)).await;
                first = false;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn framed(payload: &[u8]) -> Vec<u8> {
        let mut header = [0; 16];
        header[..4].copy_from_slice(&(payload.len() as u32).to_le_bytes());
        header[8] = 1;
        [header.as_slice(), payload].concat()
    }

    #[test]
    fn writes_two_zero_padded_credentials() {
        let data = authentication("fixture");
        assert_eq!(&data[..8], &[64, 0, 0, 0, 0, 48, 0, 0]);
        assert_eq!(&data[16..20], b"bblp");
        assert_eq!(&data[20..48], &[0; 28]);
        assert_eq!(&data[48..55], b"fixture");
        assert_eq!(&data[55..], &[0; 25]);
    }

    #[tokio::test]
    async fn rejects_unbounded_truncated_and_malformed_frames() {
        let mut too_large = [0; 16];
        too_large[..4].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(matches!(
            read_frame(&mut &too_large[..]).await,
            Err(CameraError::Size)
        ));
        let jpeg = framed(SAMPLE);
        assert!(matches!(
            read_frame(&mut &jpeg[..100]).await,
            Err(CameraError::Io(_))
        ));
        for fake in [&b"oops"[..], &[255, 216, 255, 224, 1, 2, 255, 217]] {
            assert!(matches!(
                read_frame(&mut framed(fake).as_slice()).await,
                Err(CameraError::Invalid)
            ));
        }
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(48))]
        #[test]
        fn split_and_coalesced_frames_parse_identically(
            cut in prop_oneof![0usize..17,17..SAMPLE.len()+16]
        ) {
            tokio::runtime::Builder::new_current_thread().build().unwrap().block_on(async {
                let data = [framed(SAMPLE),framed(SAMPLE)].concat();
                let mut stream = data[..cut].chain(&data[cut..]);
                for _ in 0..2 {
                    let decoded = read_frame(&mut stream).await.unwrap();
                    assert!(decoded.as_ref() == SAMPLE);
                }
            });
        }
    }

    #[tokio::test(start_paused = true)]
    async fn shares_one_upstream_and_stops_after_the_last_viewer_leaves() {
        let (tx, _) = mpsc::channel(1);
        let (camera, supervisor) = channel(tx, Duration::from_secs(5));
        let task = tokio::spawn(supervisor.run(None));
        sleep(Duration::from_secs(10)).await;
        assert!(camera.frames.borrow().is_none());
        let mut first = camera.subscribe().unwrap();
        first.next_frame().await.unwrap();
        let start = camera.frames.borrow().as_ref().unwrap().at;
        let mut second = camera.subscribe().unwrap();
        second.next_frame().await.unwrap();
        assert_eq!(camera.frames.borrow().as_ref().unwrap().at, start);
        assert!(
            timeout(Duration::from_millis(100), second.next_frame())
                .await
                .is_err()
        );
        drop(first);
        sleep(Duration::from_secs(7)).await;
        assert!(camera.frames.borrow().as_ref().unwrap().at > start);
        drop(second);
        sleep(Duration::from_secs(3)).await;
        let third = camera.subscribe().unwrap();
        sleep(Duration::from_secs(4)).await;
        assert!(camera.frames.borrow().is_some());
        drop(third);
        sleep(Duration::from_secs(6)).await;
        assert!(camera.frames.borrow().is_none());
        drop(camera);
        task.await.unwrap();
    }

    #[tokio::test]
    async fn caps_viewers_and_skips_old_frames() {
        let (tx, _) = mpsc::channel(1);
        let (camera, supervisor) = channel(tx, Duration::ZERO);
        let mut viewers: Vec<_> = (0..MAX_VIEWERS)
            .map(|_| camera.subscribe().unwrap())
            .collect();
        assert!(camera.subscribe().is_none());
        for i in 0..=200u8 {
            supervisor.publish(Bytes::from(vec![i]));
        }
        assert_eq!(viewers[0].next_frame().await.unwrap()[0], 200);
        drop(viewers);
        assert!(camera.subscribe().is_some());
    }
}
