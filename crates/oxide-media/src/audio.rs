//! Audio output for the browser process: one shared-mode WASAPI stream per playing
//! element, fed from a queue, with the device's own play position as the media clock
//! (HANDOFF §6f). Windows resamples and remixes to the device format
//! (`AUTOCONVERTPCM`). Elsewhere [`AudioOut::new`] fails and playback runs on the wall
//! clock without sound.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use crate::Micros;

/// Queued audio beyond this is dropped (the decoder only runs ~2 s ahead).
const MAX_QUEUED_SECS: usize = 6;

/// The queue between the browser's sink and the output thread.
#[derive(Default)]
struct Queue {
    samples: VecDeque<f32>,
    /// Media time of the first queued sample, once known (after a flush).
    first_pts: Option<Micros>,
    /// Media time of the first sample written to the device since the last flush.
    base_pts: Option<Micros>,
    /// Frames written to the device since the last flush.
    written: u64,
    /// The device is to drop what it holds and restart from the queue.
    flush: bool,
}

struct Shared {
    q: Mutex<Queue>,
    cv: Condvar,
    playing: AtomicBool,
    closed: AtomicBool,
    /// Volume as f32 bits.
    volume: AtomicU32,
    /// Frames the device has played since the last flush.
    played: AtomicU64,
    failed: AtomicBool,
}

/// One output stream. Dropping it stops the stream.
pub struct AudioOut {
    shared: Arc<Shared>,
    rate: u32,
    channels: u16,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl AudioOut {
    /// Opens the default output device for `rate` Hz, `channels`-channel f32 audio.
    pub fn new(rate: u32, channels: u16) -> Result<AudioOut, String> {
        if !(8000..=192_000).contains(&rate) || !(1..=8).contains(&channels) {
            return Err("unsupported audio format".into());
        }
        let shared = Arc::new(Shared {
            q: Mutex::new(Queue::default()),
            cv: Condvar::new(),
            playing: AtomicBool::new(false),
            closed: AtomicBool::new(false),
            volume: AtomicU32::new(1.0f32.to_bits()),
            played: AtomicU64::new(0),
            failed: AtomicBool::new(false),
        });
        #[cfg(windows)]
        {
            let (tx, rx) = std::sync::mpsc::channel();
            let s = shared.clone();
            let thread = std::thread::Builder::new()
                .name("oxide-audio".into())
                .spawn(move || wasapi::run(s, rate, channels, tx))
                .map_err(|e| e.to_string())?;
            rx.recv_timeout(Duration::from_secs(5)).map_err(|_| "audio device timed out".to_string())??;
            Ok(AudioOut { shared, rate, channels, thread: Some(thread) })
        }
        #[cfg(not(windows))]
        {
            let _ = shared;
            Err("no audio output on this platform".into())
        }
    }

    pub fn format(&self) -> (u32, u16) {
        (self.rate, self.channels)
    }

    /// The stream broke (device removed…): playback falls back to the wall clock.
    pub fn failed(&self) -> bool {
        self.shared.failed.load(Ordering::Relaxed)
    }

    /// Queues interleaved samples that start at media time `pts`.
    pub fn push(&self, pts: Micros, samples: &[f32]) {
        let mut q = self.shared.q.lock().unwrap_or_else(|e| e.into_inner());
        if q.first_pts.is_none() && q.base_pts.is_none() {
            q.first_pts = Some(pts);
        }
        let cap = MAX_QUEUED_SECS * self.rate as usize * self.channels as usize;
        if q.samples.len() + samples.len() <= cap {
            q.samples.extend(samples.iter().copied());
        }
        drop(q);
        self.shared.cv.notify_all();
    }

    /// Drops everything queued and playing (a seek).
    pub fn flush(&self) {
        let mut q = self.shared.q.lock().unwrap_or_else(|e| e.into_inner());
        *q = Queue { flush: true, ..Queue::default() };
        self.shared.played.store(0, Ordering::Relaxed);
        drop(q);
        self.shared.cv.notify_all();
    }

    pub fn set_playing(&self, on: bool) {
        self.shared.playing.store(on, Ordering::Relaxed);
        self.shared.cv.notify_all();
    }

    pub fn set_volume(&self, v: f32) {
        self.shared.volume.store(v.clamp(0.0, 1.0).to_bits(), Ordering::Relaxed);
    }

    /// The media time the listener hears now, once the device has played something since
    /// the last flush.
    pub fn position(&self) -> Option<Micros> {
        let base = self.shared.q.lock().unwrap_or_else(|e| e.into_inner()).base_pts?;
        let played = self.shared.played.load(Ordering::Relaxed);
        Some(base.saturating_add((played as i128 * 1_000_000 / self.rate as i128) as Micros))
    }

    /// Seconds of audio queued but not yet written to the device.
    pub fn queued(&self) -> f64 {
        let q = self.shared.q.lock().unwrap_or_else(|e| e.into_inner());
        q.samples.len() as f64 / (self.rate as f64 * self.channels as f64)
    }
}

impl Drop for AudioOut {
    fn drop(&mut self) {
        self.shared.closed.store(true, Ordering::Relaxed);
        self.shared.cv.notify_all();
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

#[cfg(windows)]
mod wasapi {
    use super::*;
    use windows::Win32::Foundation::{CloseHandle, HANDLE};
    use windows::Win32::Media::Audio::*;
    use windows::Win32::Media::KernelStreaming::WAVE_FORMAT_EXTENSIBLE;
    use windows::Win32::Media::Multimedia::KSDATAFORMAT_SUBTYPE_IEEE_FLOAT;
    use windows::Win32::System::Com::{CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx};
    use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};

    struct Device {
        client: IAudioClient,
        render: IAudioRenderClient,
        clock: IAudioClock,
        event: HANDLE,
        frames: u32,
    }

    fn open(rate: u32, channels: u16) -> windows::core::Result<Device> {
        // SAFETY: COM calls on objects this thread creates and owns; the format struct
        // outlives the Initialize call that reads it.
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            let devices: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
            let device = devices.GetDefaultAudioEndpoint(eRender, eConsole)?;
            let client: IAudioClient = device.Activate(CLSCTX_ALL, None)?;
            let mask = match channels {
                1 => 0x4,
                2 => 0x3,
                6 => 0x3f,
                8 => 0x63f,
                n => (1u32 << n) - 1,
            };
            let block = channels * 4;
            let fmt = WAVEFORMATEXTENSIBLE {
                Format: WAVEFORMATEX {
                    wFormatTag: WAVE_FORMAT_EXTENSIBLE as u16,
                    nChannels: channels,
                    nSamplesPerSec: rate,
                    nAvgBytesPerSec: rate * block as u32,
                    nBlockAlign: block,
                    wBitsPerSample: 32,
                    cbSize: 22,
                },
                Samples: WAVEFORMATEXTENSIBLE_0 { wValidBitsPerSample: 32 },
                dwChannelMask: mask,
                SubFormat: KSDATAFORMAT_SUBTYPE_IEEE_FLOAT,
            };
            let flags = AUDCLNT_STREAMFLAGS_EVENTCALLBACK | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
            // 100 ms of buffer (in 100 ns units).
            client.Initialize(AUDCLNT_SHAREMODE_SHARED, flags, 1_000_000, 0, &fmt.Format, None)?;
            let event = CreateEventW(None, false, false, None)?;
            client.SetEventHandle(event)?;
            let frames = client.GetBufferSize()?;
            let render: IAudioRenderClient = client.GetService()?;
            let clock: IAudioClock = client.GetService()?;
            Ok(Device { client, render, clock, event, frames })
        }
    }

    pub(super) fn run(s: Arc<Shared>, rate: u32, channels: u16, ready: std::sync::mpsc::Sender<Result<(), String>>) {
        let d = match open(rate, channels) {
            Ok(d) => {
                let _ = ready.send(Ok(()));
                d
            }
            Err(e) => {
                let _ = ready.send(Err(format!("audio device: {e}")));
                return;
            }
        };
        let ch = channels as usize;
        let quiet = std::env::var_os("OXIDE_CAPTURE").is_some();
        let mut started = false;
        // Device position (in its clock's units) at the last flush.
        let mut origin: u64 = 0;
        // SAFETY (whole loop): COM calls on the objects `open` made on this thread; the
        // buffer from GetBuffer is written for exactly the frames requested.
        unsafe {
            let freq = d.clock.GetFrequency().unwrap_or(rate as u64).max(1);
            loop {
                if s.closed.load(Ordering::Relaxed) {
                    break;
                }
                let playing = s.playing.load(Ordering::Relaxed);
                {
                    let mut q = s.q.lock().unwrap_or_else(|e| e.into_inner());
                    if q.flush {
                        q.flush = false;
                        let _ = d.client.Stop();
                        let _ = d.client.Reset();
                        started = false;
                        origin = 0;
                    }
                }
                if playing != started {
                    let r = if playing { d.client.Start() } else { d.client.Stop() };
                    if r.is_err() {
                        s.failed.store(true, Ordering::Relaxed);
                        break;
                    }
                    started = playing;
                }
                // Played frames since the flush, from the device clock.
                let mut pos = 0u64;
                if d.clock.GetPosition(&mut pos, None).is_ok() {
                    let frames = (pos.saturating_sub(origin) as u128 * rate as u128 / freq as u128) as u64;
                    s.played.store(frames, Ordering::Relaxed);
                }
                if started {
                    let padding = d.client.GetCurrentPadding().unwrap_or(d.frames);
                    let room = d.frames.saturating_sub(padding) as usize;
                    let mut q = s.q.lock().unwrap_or_else(|e| e.into_inner());
                    let n = room.min(q.samples.len() / ch);
                    if n > 0 {
                        match d.render.GetBuffer(n as u32) {
                            Ok(p) => {
                                let out = std::slice::from_raw_parts_mut(p as *mut f32, n * ch);
                                let vol = if quiet { 0.0 } else { f32::from_bits(s.volume.load(Ordering::Relaxed)) };
                                for (o, v) in out.iter_mut().zip(q.samples.drain(..n * ch)) {
                                    // The samples come from a page.
                                    *o = if v.is_finite() { (v * vol).clamp(-1.0, 1.0) } else { 0.0 };
                                }
                                let _ = d.render.ReleaseBuffer(n as u32, 0);
                                if q.base_pts.is_none() {
                                    q.base_pts = q.first_pts.take();
                                }
                                q.written += n as u64;
                            }
                            Err(_) => {
                                s.failed.store(true, Ordering::Relaxed);
                                break;
                            }
                        }
                    }
                    drop(q);
                    WaitForSingleObject(d.event, 20);
                } else {
                    let q = s.q.lock().unwrap_or_else(|e| e.into_inner());
                    let _ = s.cv.wait_timeout(q, Duration::from_millis(20));
                }
            }
            let _ = d.client.Stop();
            let _ = CloseHandle(d.event);
        }
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use std::time::Instant;

    #[test]
    fn the_device_position_is_the_media_clock() {
        // Silent: zeros at volume 0. Machines without an output device skip.
        let out = match AudioOut::new(48_000, 2) {
            Ok(o) => o,
            Err(e) => {
                eprintln!("no audio device ({e}): skipped");
                return;
            }
        };
        out.set_volume(0.0);
        out.push(5_000_000, &vec![0.0; 48_000 * 2]);
        assert_eq!(out.position(), None, "nothing played yet");
        out.set_playing(true);
        let start = Instant::now();
        while out.position().is_none_or(|p| p < 5_200_000) {
            assert!(start.elapsed() < Duration::from_secs(3), "position {:?}", out.position());
            std::thread::sleep(Duration::from_millis(10));
        }
        // Paused: the position holds.
        out.set_playing(false);
        std::thread::sleep(Duration::from_millis(60));
        let p = out.position().unwrap();
        std::thread::sleep(Duration::from_millis(100));
        assert_eq!(out.position(), Some(p));
        assert!(p < 6_000_000);
        // A flush starts over at the next audio's timestamp.
        out.flush();
        assert_eq!(out.position(), None);
        out.push(10_000_000, &vec![0.0; 9_600]);
        out.set_playing(true);
        let start = Instant::now();
        while out.position().is_none() {
            assert!(start.elapsed() < Duration::from_secs(3));
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(out.position().unwrap() >= 10_000_000);
    }
}
