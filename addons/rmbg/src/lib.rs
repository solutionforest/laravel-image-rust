#![doc = include_str!("../README.md")]
#![forbid(unsafe_code)]

mod cutout;
mod model;

use std::env;
use std::path::PathBuf;
use std::sync::{Condvar, Mutex};

use fast_image_resize::Resizer;
use image::GrayImage;
use laravel_image::{Error, Image, ImageAddon};
use ort::session::Session;

use cutout::{Cutout, Options};
use model::Preset;

/// A pool of ONNX sessions shared by requests to `addon=rmbg`.
#[derive(Debug)]
pub struct RmbgAddon {
    preset: Preset,
    sessions: Mutex<Vec<Session>>,
    available: Condvar,
}

fn path(key: &str) -> Result<PathBuf, Error> {
    env::var_os(key)
        .map(PathBuf::from)
        .filter(|p| p.is_file())
        .ok_or_else(|| Error::DriverUnavailable(format!("{key} must point to a local file")))
}

fn setting(key: &str, default: &str) -> Result<String, Error> {
    match env::var(key) {
        Ok(value) => Ok(value),
        Err(env::VarError::NotPresent) => Ok(default.to_owned()),
        Err(env::VarError::NotUnicode(_)) => Err(Error::InvalidConfig("invalid RMBG setting")),
    }
}

fn count(key: &str) -> Result<usize, Error> {
    setting(key, "1")?
        .parse()
        .ok()
        .filter(|n| (1..=64).contains(n))
        .ok_or_else(|| Error::DriverUnavailable(format!("{key} must be 1..=64")))
}

fn unavailable(error: impl std::fmt::Display) -> Error {
    Error::DriverUnavailable(format!("rmbg: {error}"))
}

impl RmbgAddon {
    /// Loads the process-wide runtime from `RMBG_RUNTIME` and the model from `RMBG_MODEL`.
    /// Call once before using any other `ort` API. `RMBG_PRESET` selects `u2net`
    /// (default), `isnet`, `isnet_anime` or `birefnet`. `RMBG_SESSIONS` and
    /// `RMBG_INTRA_THREADS` both default to 1.
    ///
    /// # Errors
    ///
    /// Returns an error for invalid configuration, runtime or model.
    pub fn from_env() -> Result<Self, Error> {
        let runtime = path("RMBG_RUNTIME")?.canonicalize().map_err(unavailable)?;
        let model = path("RMBG_MODEL")?;
        let preset = Preset::parse(&setting("RMBG_PRESET", "u2net")?)?;
        let size = count("RMBG_SESSIONS")?;
        let threads = count("RMBG_INTRA_THREADS")?;
        let environment = ort::init_from(runtime)
            .map_err(unavailable)?
            .build()
            .map_err(unavailable)?;
        let mut sessions = Vec::with_capacity(size);
        for _ in 0..size {
            let session = Session::builder(&environment)
                .map_err(unavailable)?
                .with_intra_threads(threads)
                .map_err(unavailable)?
                .commit_from_file(&model)
                .map_err(unavailable)?;
            preset.check(&session)?;
            sessions.push(session);
        }
        Ok(Self {
            preset,
            sessions: Mutex::new(sessions),
            available: Condvar::new(),
        })
    }

    fn mask(&self, image: &Image) -> Result<GrayImage, Error> {
        let mut idle = self.sessions.lock().map_err(unavailable)?;
        let mut session = loop {
            if let Some(session) = idle.pop() {
                break session;
            }
            idle = self.available.wait(idle).map_err(unavailable)?;
        };
        drop(idle);

        // Only a pool slot (not the lock) is held during inference. Return
        // the slot on model errors too, before upscaling the mask.
        let result = self.preset.predict(&mut session, image.rgba());
        self.sessions.lock().map_err(unavailable)?.push(session);
        self.available.notify_one();
        let small = result?;
        let (width, height) = image.dimensions();
        let mut mask = GrayImage::new(width, height);
        Resizer::new()
            .resize(&small, &mut mask, None)
            .map_err(unavailable)?;
        Ok(mask)
    }
}

impl ImageAddon for RmbgAddon {
    fn name(&self) -> &'static str {
        "rmbg"
    }

    fn apply(&self, image: Image, options: &str) -> Result<Image, Error> {
        let options = Options::parse(options)?;
        let mask = self.mask(&image)?;
        image.transform(&Cutout { options, mask })
    }
}
