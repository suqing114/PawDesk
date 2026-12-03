//! Sound playback (Bongo Cat Mver key sounds, Live2D motion sounds).
//! Decoding/output run on a dedicated thread (rodio's stream is not Send).

use std::collections::HashMap;
use std::io::Cursor;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc::{channel, Sender};
use std::sync::{Arc, Mutex, OnceLock};

enum Cmd {
    Play { group: u64, data: Arc<Vec<u8>>, exclusive: bool },
    StopGroup(u64),
}

static TX: OnceLock<Mutex<Sender<Cmd>>> = OnceLock::new();
/// Master volume 0..1 (AppSettings.Sound.Volume / 100), stored as f32 bits.
static VOLUME: AtomicU32 = AtomicU32::new(0x3f000000); // 0.5
static NEXT_GROUP: AtomicU64 = AtomicU64::new(1);

/// A fresh id for one sound owner (a draw object / model).
pub fn new_group() -> u64 {
    NEXT_GROUP.fetch_add(1, Ordering::Relaxed)
}

pub fn set_volume(v: f32) {
    VOLUME.store(v.clamp(0.0, 1.0).to_bits(), Ordering::Relaxed);
}

fn volume() -> f32 {
    f32::from_bits(VOLUME.load(Ordering::Relaxed))
}

fn sender() -> Option<std::sync::MutexGuard<'static, Sender<Cmd>>> {
    let m = TX.get_or_init(|| {
        let (tx, rx) = channel::<Cmd>();
        std::thread::Builder::new()
            .name("audio".into())
            .spawn(move || {
                let Ok((_stream, handle)) = rodio::OutputStream::try_default() else {
                    crate::engine::log("audio: no output device");
                    // drain so senders never block/fail loudly
                    while rx.recv().is_ok() {}
                    return;
                };
                let mut sinks: HashMap<u64, Vec<rodio::Sink>> = HashMap::new();
                let mut last_vol = -1.0f32;
                loop {
                    let cmd = match rx.recv_timeout(std::time::Duration::from_millis(200)) {
                        Ok(c) => Some(c),
                        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => None,
                        Err(_) => return,
                    };
                    let vol = volume();
                    match cmd {
                        Some(Cmd::Play { group, data, exclusive }) => {
                            let list = sinks.entry(group).or_default();
                            if exclusive {
                                for s in list.drain(..) {
                                    s.stop();
                                }
                            }
                            let cur = Cursor::new(data.as_ref().clone());
                            match (rodio::Sink::try_new(&handle), rodio::Decoder::new(cur)) {
                                (Ok(sink), Ok(src)) => {
                                    sink.set_volume(vol);
                                    sink.append(src);
                                    list.push(sink);
                                }
                                (_, Err(e)) => crate::engine::log(format!("audio: cannot decode sound: {e}")),
                                (Err(e), _) => crate::engine::log(format!("audio: {e}")),
                            }
                        }
                        Some(Cmd::StopGroup(g)) => {
                            for s in sinks.remove(&g).into_iter().flatten() {
                                s.stop();
                            }
                        }
                        None => {}
                    }
                    // housekeeping: drop finished sinks, follow volume changes
                    for list in sinks.values_mut() {
                        list.retain(|s| !s.empty());
                        if vol != last_vol {
                            for s in list.iter() {
                                s.set_volume(vol);
                            }
                        }
                    }
                    last_vol = vol;
                }
            })
            .ok();
        Mutex::new(tx)
    });
    m.lock().ok()
}

/// Play encoded audio (FLAC/WAV/OGG/MP3 as supported by rodio). With
/// `exclusive`, sounds already playing in the same group are stopped first.
pub fn play(group: u64, data: Arc<Vec<u8>>, exclusive: bool) {
    if volume() <= 0.0 {
        return;
    }
    if let Some(tx) = sender() {
        let _ = tx.send(Cmd::Play { group, data, exclusive });
    }
}

pub fn stop_group(group: u64) {
    if let Some(tx) = sender() {
        let _ = tx.send(Cmd::StopGroup(group));
    }
}
