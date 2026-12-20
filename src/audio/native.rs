//! CoreAudio and WASAPI use the device's native format. Conversion keeps the
//! model interface mono, signed, and independent of the hardware clock.

use std::{
    collections::VecDeque,
    sync::{
        Mutex, OnceLock,
        atomic::{AtomicU64, AtomicUsize, Ordering},
        mpsc as std_mpsc,
    },
    time::{Duration, Instant},
};

use cpal::{
    Device, FromSample, Sample, SampleFormat, SizedSample, Stream, StreamConfig,
    traits::{DeviceTrait, HostTrait, StreamTrait},
};
use tokio::sync::watch;

use super::{rate::Converter, *};

#[derive(Default)]
pub(super) struct CpalAudio {
    output: Mutex<Output>,
}

#[derive(Default)]
struct Output {
    generation: u64,
    player: Option<Player>,
}

struct Player {
    id: u64,
    opened: Instant,
    tx: mpsc::Sender<Pcm>,
    error: watch::Receiver<Option<String>>,
    progress: Arc<Progress>,
}

/// All cpal/WASAPI streams are created, owned and dropped on ONE dedicated
/// thread. Opening them from varying tokio workers gave
/// RPC_E_CHANGED_MODE ("Cannot change thread mode after it is set",
/// os error -2147417850) on Aly's laptop: WASAPI binds a stream to the COM
/// apartment of its creating thread, and some workers were already STA.
enum AudioCmd {
    Capture {
        tx: mpsc::Sender<Result<Pcm, AudioError>>,
        failed: mpsc::Sender<AudioError>,
        reply: std_mpsc::Sender<Result<(), AudioError>>,
    },
    OpenPlayer {
        id: u64,
        reply: std_mpsc::Sender<Result<PlayerParts, AudioError>>,
    },
    DropPlayer(u64),
    DropAllPlayers,
}

struct PlayerParts {
    tx: mpsc::Sender<Pcm>,
    error: watch::Receiver<Option<String>>,
    progress: Arc<Progress>,
}

fn audio_thread() -> &'static std_mpsc::Sender<AudioCmd> {
    static THREAD: OnceLock<std_mpsc::Sender<AudioCmd>> = OnceLock::new();
    THREAD.get_or_init(|| {
        let (tx, rx) = std_mpsc::channel::<AudioCmd>();
        std::thread::Builder::new()
            .name("alydeskai-audio".into())
            .spawn(move || {
                #[cfg(target_os = "windows")]
                unsafe {
                    use windows_sys::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx};
                    // MTA once, on this thread only; never uninitialize
                    // while streams may live here.
                    let _ = CoInitializeEx(std::ptr::null(), COINIT_MULTITHREADED as u32);
                }
                let mut captures: Vec<(mpsc::Sender<Result<Pcm, AudioError>>, Stream)> = Vec::new();
                let mut players: Vec<(u64, Stream)> = Vec::new();
                loop {
                    match rx.recv_timeout(Duration::from_millis(250)) {
                        Ok(AudioCmd::Capture { tx, failed, reply }) => {
                            match microphone(tx.clone(), failed) {
                                Ok(stream) => {
                                    captures.push((tx, stream));
                                    let _ = reply.send(Ok(()));
                                }
                                Err(error) => {
                                    let _ = reply.send(Err(error));
                                }
                            }
                        }
                        Ok(AudioCmd::OpenPlayer { id, reply }) => match Player::open_stream() {
                            Ok((stream, parts)) => {
                                players.push((id, stream));
                                let _ = reply.send(Ok(parts));
                            }
                            Err(error) => {
                                let _ = reply.send(Err(error));
                            }
                        },
                        Ok(AudioCmd::DropPlayer(id)) => {
                            players.retain(|(player_id, _)| *player_id != id);
                        }
                        Ok(AudioCmd::DropAllPlayers) => players.clear(),
                        Err(std_mpsc::RecvTimeoutError::Timeout) => {}
                        Err(std_mpsc::RecvTimeoutError::Disconnected) => return,
                    }
                    captures.retain(|(tx, _)| !tx.is_closed());
                }
            })
            .expect("spawn audio thread");
        tx
    })
}

fn stale_config(error: &str) -> bool {
    error.contains("no longer valid") || error.contains("configuration")
}

#[derive(Default)]
struct Progress {
    packets: AtomicUsize,
    drain_ns: AtomicU64,
}

fn unavailable(error: impl ToString) -> AudioError {
    AudioError::Unavailable(error.to_string())
}

// Both directions use the device's advertised sample format and layout.
macro_rules! build_stream {
    ($build:ident, $device:expr, $supported:expr, $($arg:expr),+) => {{
        let supported = $supported.map_err(unavailable)?;
        let config = supported.config();
        match supported.sample_format() {
            SampleFormat::F32 => $build::<f32>($device, config, $($arg),+),
            SampleFormat::F64 => $build::<f64>($device, config, $($arg),+),
            SampleFormat::I16 => $build::<i16>($device, config, $($arg),+),
            SampleFormat::I24 => $build::<cpal::I24>($device, config, $($arg),+),
            SampleFormat::I32 => $build::<i32>($device, config, $($arg),+),
            SampleFormat::U16 => $build::<u16>($device, config, $($arg),+),
            other => return Err(unavailable(other)),
        }.map_err(unavailable)?
    }};
}

impl AudioBackend for CpalAudio {
    fn capture_16k(&self) -> BoxStream<'static, Result<Pcm, AudioError>> {
        let (tx, rx) = mpsc::channel(QUEUE_DEPTH);
        tokio::spawn(async move {
            // One rebuild if the device config went stale mid-session.
            for attempt in 0..2 {
                let (failed, mut errors) = mpsc::channel(1);
                let (reply_tx, reply_rx) = std_mpsc::channel();
                let opened = audio_thread()
                    .send(AudioCmd::Capture {
                        tx: tx.clone(),
                        failed,
                        reply: reply_tx,
                    })
                    .map_err(|_| unavailable("audio thread gone"))
                    .and_then(|()| {
                        reply_rx
                            .recv()
                            .map_err(|_| unavailable("audio thread gone"))?
                    });
                let error = match opened {
                    Err(error) => error,
                    Ok(()) => tokio::select! {
                        _ = tx.closed() => return,
                        Some(error) = errors.recv() => error,
                    },
                };
                if attempt == 0 && stale_config(&error.to_string()) {
                    continue;
                }
                let _ = tx.send(Err(error)).await;
                return;
            }
        });
        capture_stream(rx)
    }

    fn play_24k(&self, pcm: Pcm) -> BoxFuture<'_, Result<(), AudioError>> {
        let generation = self.output.lock().unwrap().generation;
        Box::pin(async move {
            let (tx, progress, mut error) = {
                let mut output = self.output.lock().unwrap();
                if pcm.is_empty() || generation != output.generation {
                    return Ok(());
                }
                if output.player.is_none()
                    || output
                        .player
                        .as_ref()
                        .is_some_and(|player| player.error.borrow().is_some())
                {
                    // Stream config went stale (device changed): drop and
                    // rebuild instead of failing every later command.
                    if let Some(old) = output.player.take() {
                        let _ = audio_thread().send(AudioCmd::DropPlayer(old.id));
                    }
                    output.player = Some(Player::open()?);
                }
                let player = output.player.as_ref().unwrap();
                (
                    player.tx.clone(),
                    player.progress.clone(),
                    player.error.clone(),
                )
            };
            for packet in pcm.chunks(480) {
                tokio::select! {
                    biased;
                    failure = error.wait_for(Option::is_some) => {
                        // The error sender and data receiver close together on flush.
                        return match failure {
                            Ok(message) => Err(AudioError::Playback(message.clone().unwrap())),
                            Err(_) => Ok(()),
                        };
                    }
                    slot = tx.reserve() => {
                        let Ok(slot) = slot else { return Ok(()) };
                        progress.packets.fetch_add(1, Ordering::Release);
                        slot.send(packet.to_vec());
                    }
                }
            }
            Ok(())
        })
    }

    fn flush_playback(&self) -> BoxFuture<'_, Result<(), AudioError>> {
        Box::pin(async {
            let mut output = self.output.lock().unwrap();
            output.generation += 1;
            // Destroy the stream on the audio thread, including
            // callback-local samples and device buffers.
            output.player = None;
            let _ = audio_thread().send(AudioCmd::DropAllPlayers);
            Ok(())
        })
    }

    fn is_playing(&self) -> bool {
        self.output
            .lock()
            .unwrap()
            .player
            .as_ref()
            .is_some_and(|player| {
                player.error.borrow().is_none()
                    && (player.progress.packets.load(Ordering::Acquire) != 0
                        || player.opened.elapsed().as_nanos()
                            < u128::from(player.progress.drain_ns.load(Ordering::Acquire)))
            })
    }
}

fn microphone(
    tx: mpsc::Sender<Result<Pcm, AudioError>>,
    failed: mpsc::Sender<AudioError>,
) -> Result<Stream, AudioError> {
    let device = cpal::default_host()
        .default_input_device()
        .ok_or_else(|| unavailable(std::io::ErrorKind::NotFound))?;
    let stream = build_stream!(input, &device, device.default_input_config(), tx, failed);
    stream.play().map_err(unavailable)?;
    Ok(stream)
}

fn input<T: SizedSample>(
    device: &Device,
    config: StreamConfig,
    tx: mpsc::Sender<Result<Pcm, AudioError>>,
    failed: mpsc::Sender<AudioError>,
) -> Result<Stream, cpal::Error>
where
    f32: FromSample<T>,
{
    let mut resample = Converter::new(config.sample_rate, 16_000);
    let mut packet = Vec::with_capacity(CAPTURE_SAMPLES);
    let channels = usize::from(config.channels);
    device.build_input_stream(
        config,
        move |data: &[T], _| {
            for frame in data.chunks_exact(channels) {
                let mono =
                    frame.iter().map(|&s| f32::from_sample(s)).sum::<f32>() / channels as f32;
                resample.push(mono, |sample| {
                    packet.push(i16::from_sample(sample));
                    if packet.len() == CAPTURE_SAMPLES {
                        // Never block the hardware callback on a slow consumer.
                        let complete =
                            std::mem::replace(&mut packet, Vec::with_capacity(CAPTURE_SAMPLES));
                        let _ = tx.try_send(Ok(complete));
                    }
                });
            }
        },
        move |error| report_capture_error(error, &failed),
        None,
    )
}

fn report_capture_error(error: cpal::Error, failed: &mpsc::Sender<AudioError>) {
    if error.kind() == cpal::ErrorKind::Xrun {
        tracing::debug!("Ignoring transient audio capture xrun: {error}");
        return;
    }
    let _ = failed.try_send(AudioError::Capture(error.to_string()));
}

impl Player {
    fn open() -> Result<Self, AudioError> {
        static NEXT_ID: AtomicU64 = AtomicU64::new(1);
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        let (reply_tx, reply_rx) = std_mpsc::channel();
        audio_thread()
            .send(AudioCmd::OpenPlayer {
                id,
                reply: reply_tx,
            })
            .map_err(|_| unavailable("audio thread gone"))?;
        let parts = reply_rx
            .recv()
            .map_err(|_| unavailable("audio thread gone"))??;
        Ok(Self {
            id,
            opened: Instant::now(),
            tx: parts.tx,
            error: parts.error,
            progress: parts.progress,
        })
    }

    /// Runs only on the dedicated audio thread.
    fn open_stream() -> Result<(Stream, PlayerParts), AudioError> {
        let device = cpal::default_host()
            .default_output_device()
            .ok_or_else(|| unavailable(std::io::ErrorKind::NotFound))?;
        let (tx, rx) = mpsc::channel(QUEUE_DEPTH);
        let (failed, error) = watch::channel(None);
        let progress = Arc::new(Progress::default());
        let stream = build_stream!(
            output,
            &device,
            device.default_output_config(),
            rx,
            failed,
            progress.clone()
        );
        stream.play().map_err(unavailable)?;
        Ok((
            stream,
            PlayerParts {
                tx,
                error,
                progress,
            },
        ))
    }
}

fn output<T: SizedSample + FromSample<f32>>(
    device: &Device,
    config: StreamConfig,
    mut rx: mpsc::Receiver<Pcm>,
    failed: watch::Sender<Option<String>>,
    progress: Arc<Progress>,
) -> Result<Stream, cpal::Error> {
    let mut resample = Converter::new(24_000, config.sample_rate);
    let mut samples = VecDeque::with_capacity(config.sample_rate.div_ceil(50) as usize);
    device.build_output_stream(
        config,
        move |data: &mut [T], info| {
            let mut played = 0;
            let mut completed = 0;
            // CPAL pre-fills the remainder with silence on underrun.
            'frames: for frame in data.chunks_exact_mut(usize::from(config.channels)) {
                while samples.is_empty() {
                    let Ok(packet) = rx.try_recv() else {
                        break 'frames;
                    };
                    for sample in packet {
                        resample.push(f32::from_sample(sample), |s| samples.push_back(s));
                    }
                    if samples.is_empty() {
                        completed += 1;
                    }
                }
                frame.fill(T::from_sample(samples.pop_front().unwrap()));
                played += 1;
                if samples.is_empty() {
                    completed += 1;
                }
            }
            if played > 0 {
                let duration =
                    Duration::from_secs_f64(f64::from(played) / f64::from(config.sample_rate));
                let end = info.timestamp().playback + duration;
                progress
                    .drain_ns
                    .store(end.as_nanos() as u64, Ordering::Release);
            }
            if completed > 0 {
                progress.packets.fetch_sub(completed, Ordering::Release);
            }
        },
        move |error| {
            let _ = failed.send(Some(error.to_string()));
        },
        None,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capture_ignores_xruns_and_reports_device_loss() {
        let (failed, mut errors) = mpsc::channel(1);

        report_capture_error(cpal::ErrorKind::Xrun.into(), &failed);
        assert_eq!(
            errors.try_recv().unwrap_err(),
            mpsc::error::TryRecvError::Empty
        );

        let error = cpal::Error::new(cpal::ErrorKind::DeviceNotAvailable);
        let message = error.to_string();
        report_capture_error(error, &failed);
        assert!(matches!(errors.try_recv(), Ok(AudioError::Capture(error)) if error == message));
    }
}
