//! Audio outputs behind one trait: WASAPI shared mode (README §8.1), a real-time null
//! output (`LOREM_NULL_OUTPUT=1`: plays nothing, consumes audio at the device rate) and
//! a lossless capture output for tests (stores everything written, never underruns).

use crate::sys::sync::Event;
use crate::sys::wasapi::{self, SharedStream};
use std::sync::{Arc, Mutex};
use std::time::Instant;

/// The format the engine renders in (interleaved `f32`).
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct OutFormat {
    pub rate: u32,
    pub channels: u16,
    pub mask: u32,
}

#[derive(Clone, Debug)]
pub struct OutputError {
    pub message: String,
    /// The device disappeared (unplugged / disabled).
    pub device_lost: bool,
}

impl OutputError {
    fn msg(m: impl Into<String>) -> OutputError {
        OutputError {
            message: m.into(),
            device_lost: false,
        }
    }
}

impl From<crate::sys::SysError> for OutputError {
    fn from(e: crate::sys::SysError) -> OutputError {
        OutputError {
            device_lost: wasapi::is_device_lost(&e),
            message: e.to_string(),
        }
    }
}

pub trait Output {
    fn format(&self) -> OutFormat;
    fn buffer_frames(&self) -> u32;
    /// Frames queued but not played yet.
    fn padding(&mut self) -> Result<u32, OutputError>;
    /// Lets `fill` produce `frames` interleaved frames.
    fn write(&mut self, frames: u32, fill: &mut dyn FnMut(&mut [f32])) -> Result<(), OutputError>;
    fn start(&mut self) -> Result<(), OutputError>;
    fn stop(&mut self) -> Result<(), OutputError>;
    /// Drops the queued frames (stopped stream).
    fn reset(&mut self) -> Result<(), OutputError>;
    /// Sleeps until the device wants data, `wake` is set or `timeout_ms` passes.
    fn wait(&mut self, wake: &Event, timeout_ms: u32);
    /// Capture outputs never pad underruns with silence; the writer waits for data.
    fn lossless(&self) -> bool {
        false
    }
}

/// Which output the engine opens.
#[derive(Clone)]
pub enum OutputKind {
    /// Default device, shared mode, buffer length in ms.
    Wasapi { buffer_ms: u32 },
    /// Silent device that consumes audio in real time.
    Null { format: OutFormat },
    /// Test sink: records every frame, runs as fast as data arrives.
    Capture {
        format: OutFormat,
        sink: Arc<Mutex<Vec<f32>>>,
    },
}

impl OutputKind {
    /// Null output used when `LOREM_NULL_OUTPUT=1` (no sound during development).
    pub fn null() -> OutputKind {
        OutputKind::Null {
            format: OutFormat {
                rate: 48000,
                channels: 2,
                mask: 0x3,
            },
        }
    }

    pub fn from_env() -> OutputKind {
        match std::env::var("LOREM_NULL_OUTPUT") {
            Ok(v) if v.trim() == "1" => OutputKind::null(),
            _ => OutputKind::Wasapi { buffer_ms: 100 },
        }
    }

    pub fn open(&self) -> Result<Box<dyn Output>, OutputError> {
        match self {
            OutputKind::Wasapi { buffer_ms } => {
                let s = SharedStream::open_default(*buffer_ms)?;
                Ok(Box::new(WasapiOutput(s)))
            }
            OutputKind::Null { format } => Ok(Box::new(NullOutput::new(*format, None))),
            OutputKind::Capture { format, sink } => {
                Ok(Box::new(NullOutput::new(*format, Some(Arc::clone(sink)))))
            }
        }
    }
}

struct WasapiOutput(SharedStream);

impl Output for WasapiOutput {
    fn format(&self) -> OutFormat {
        let f = self.0.format();
        OutFormat {
            rate: f.rate,
            channels: f.channels,
            mask: f.mask,
        }
    }

    fn buffer_frames(&self) -> u32 {
        self.0.buffer_frames()
    }

    fn padding(&mut self) -> Result<u32, OutputError> {
        Ok(self.0.padding()?)
    }

    fn write(&mut self, frames: u32, fill: &mut dyn FnMut(&mut [f32])) -> Result<(), OutputError> {
        Ok(self.0.write(frames, fill)?)
    }

    fn start(&mut self) -> Result<(), OutputError> {
        Ok(self.0.start()?)
    }

    fn stop(&mut self) -> Result<(), OutputError> {
        Ok(self.0.stop()?)
    }

    fn reset(&mut self) -> Result<(), OutputError> {
        Ok(self.0.reset()?)
    }

    fn wait(&mut self, wake: &Event, timeout_ms: u32) {
        let _ = crate::sys::sync::wait_any(&[self.0.event(), wake], timeout_ms);
    }
}

/// Null / capture device: a 100 ms buffer drained by the wall clock (null) or emptied
/// instantly into `sink` (capture).
struct NullOutput {
    format: OutFormat,
    buffer: u32,
    queued: f64,
    last: Instant,
    running: bool,
    sink: Option<Arc<Mutex<Vec<f32>>>>,
    scratch: Vec<f32>,
}

impl NullOutput {
    fn new(format: OutFormat, sink: Option<Arc<Mutex<Vec<f32>>>>) -> NullOutput {
        let buffer = format.rate / 10;
        NullOutput {
            format,
            buffer,
            queued: 0.0,
            last: Instant::now(),
            running: false,
            scratch: vec![0.0; buffer as usize * format.channels as usize],
            sink,
        }
    }

    fn drain(&mut self) {
        let now = Instant::now();
        if self.running {
            let el = now.duration_since(self.last).as_secs_f64() * f64::from(self.format.rate);
            self.queued = (self.queued - el).max(0.0);
        }
        self.last = now;
    }
}

impl Output for NullOutput {
    fn format(&self) -> OutFormat {
        self.format
    }

    fn buffer_frames(&self) -> u32 {
        self.buffer
    }

    fn padding(&mut self) -> Result<u32, OutputError> {
        if self.sink.is_some() {
            return Ok(0);
        }
        self.drain();
        Ok(self.queued.ceil() as u32)
    }

    fn write(&mut self, frames: u32, fill: &mut dyn FnMut(&mut [f32])) -> Result<(), OutputError> {
        let frames = frames.min(self.buffer);
        let n = frames as usize * self.format.channels as usize;
        let buf = &mut self.scratch[..n];
        fill(buf);
        if let Some(sink) = &self.sink {
            let mut s = sink
                .lock()
                .map_err(|_| OutputError::msg("capture sink poisoned"))?;
            s.extend_from_slice(buf);
        } else {
            self.drain();
            self.queued += f64::from(frames);
        }
        Ok(())
    }

    fn start(&mut self) -> Result<(), OutputError> {
        self.drain();
        self.running = true;
        Ok(())
    }

    fn stop(&mut self) -> Result<(), OutputError> {
        self.drain();
        self.running = false;
        Ok(())
    }

    fn reset(&mut self) -> Result<(), OutputError> {
        self.queued = 0.0;
        Ok(())
    }

    fn wait(&mut self, wake: &Event, timeout_ms: u32) {
        let t = if self.sink.is_some() { 1 } else { 10 };
        let _ = wake.wait(timeout_ms.min(t));
    }

    fn lossless(&self) -> bool {
        self.sink.is_some()
    }
}
